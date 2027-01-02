mod browser;
mod config;
mod daemon;
mod highlight;
mod icon;
mod listing;
mod pane;
mod preview;
mod runtime;
mod service;
mod settings;
mod setup;
mod style;
mod tray;

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use iced::clipboard;
use iced::keyboard::{self, key::Named, Key, Modifiers};
use iced::widget::{button, column, container, row, rule, text, Space};
use iced::{window, Alignment, Element, Length, Point, Subscription, Task, Theme};

use config::{AnchorDraft, Draft};
use icon::{icon, Icon};
use listing::{
    base_name, child, client_dir, client_ignore, client_roots, collapse_trail, crumb_head,
    local_crumbs, parent, sort_entries, CrumbTrail, HubAnchor, HubDir, HubEntry, SortKey,
};

fn title(app: &App, _window: window::Id) -> String {
    match (app.page, &app.selected) {
        (Page::Preview, _) => "Preview - sinkd".into(),
        (Page::Settings, _) => "Settings - sinkd".into(),
        (Page::Setup, _) => "Set up sinkd".into(),
        (Page::Browse, Some(_)) if app.dir.is_empty() => {
            format!("{} - sinkd", base_name(&app.selected_path))
        }
        (Page::Browse, Some(_)) => format!("{} - sinkd", base_name(&app.dir)),
        (Page::Browse, None) => "sinkd".into(),
    }
}

fn theme(app: &App, _window: window::Id) -> Theme {
    app.theme.clone()
}

fn view<'a>(app: &'a App, _window: window::Id) -> Element<'a, Message> {
    app.view()
}

fn window_settings() -> window::Settings {
    window::Settings {
        size: iced::Size::new(1320.0, 760.0),
        min_size: Some(iced::Size::new(760.0, 480.0)),
        exit_on_close_request: false,
        icon: window::icon::from_file_data(
            include_bytes!("../assets/brand/mac-256.png"),
            Some(image::ImageFormat::Png),
        )
        .ok(),
        ..window::Settings::default()
    }
}

fn subscription(_app: &App) -> Subscription<Message> {
    Subscription::batch([
        iced::time::every(Duration::from_secs(2)).map(|_| Message::Poll),
        keyboard::listen().map(Message::Key),
        iced::event::listen_with(ui_event),
        window::close_requests().map(Message::CloseWindow),
        tray::listen().map(Message::Tray),
    ])
}

fn tray_mode(status: &daemon::Status) -> tray::Mode {
    if status.syncing {
        tray::Mode::Sync
    } else if status.error {
        tray::Mode::Error
    } else if status.hub != "online" {
        tray::Mode::Offline
    } else {
        tray::Mode::Idle
    }
}

fn ui_event(event: iced::Event, _status: iced::event::Status, _id: window::Id) -> Option<Message> {
    match event {
        iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
            Some(Message::Pointer(position))
        }
        iced::Event::Window(window::Event::Resized(size)) => Some(Message::Resize(size)),
        _ => None,
    }
}

fn main() -> iced::Result {
    // The Mac app ships sinkd and sinkd-srv next to this binary.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let mut paths = vec![dir.to_path_buf()];
            if let Some(path) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&path));
            }
            if let Ok(joined) = std::env::join_paths(paths) {
                std::env::set_var("PATH", joined);
            }
        }
    }
    iced::daemon(App::boot, App::update, view)
        .title(title)
        .theme(theme)
        .subscription(subscription)
        .font(include_bytes!("../assets/fonts/moonhouse.ttf"))
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    Browse,
    Settings,
    Preview,
    Setup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowseLevel {
    Hub,
    Anchor,
}

pub(crate) struct ContextMenu {
    pub name: String,
    pub at: Point,
}

#[derive(Debug, Clone)]
pub(crate) struct Victim {
    key: String,
    rel: String,
    pub name: String,
    path: std::path::PathBuf,
}

struct Notice {
    text: String,
    error: bool,
    at: Instant,
}

struct App {
    theme: Theme,
    page: Page,
    /// Set when the file on disk did not parse. Save stays off so a click cannot wipe it.
    blocked: Option<String>,
    draft: Draft,
    /// What is on disk, to tell whether the form has unsaved edits.
    saved: Draft,
    new_anchor: String,
    code: String,
    pair_user: String,
    pair_password: String,
    pair_link: String,
    pair_show: bool,
    pair_ask: Option<String>,
    notice: Option<Notice>,
    running: bool,
    paused: bool,
    syncing: bool,
    seen_conflicts: usize,
    conflicts_ready: bool,
    window_id: Option<window::Id>,
    tray: Option<tray::Handle>,
    manager: service::Manager,
    /// A daemon action (start, stop, restart, pair) is in flight.
    busy: bool,
    /// A hub listing is in flight.
    loading: bool,
    list_error: Option<String>,
    hub: Vec<HubAnchor>,
    level: BrowseLevel,
    parent_entries: Option<Vec<HubEntry>>,
    parent_for: Option<String>,
    parent_gen: u64,
    menu: Option<ContextMenu>,
    crumb_menu: Option<Vec<(String, String)>>,
    marks: BTreeSet<(String, String)>,
    /// Local paths moved to the trash or deleted. Hidden until the hub listing drops them.
    gone: BTreeSet<(String, String)>,
    vim: bool,
    pending_g: bool,
    /// After `l` enters a folder, select the first row once the listing arrives.
    select_first: bool,
    confirm: Option<Vec<Victim>>,
    /// Folders Save is about to stop syncing. `None` when that confirm is closed.
    stop_ask: Option<Vec<String>>,
    cursor: Point,
    window: iced::Size,
    middle_view: (f32, f32),
    parent_view: (f32, f32),
    selected: Option<String>,
    selected_path: String,
    dir: String,
    head: Option<u64>,
    entries: Vec<HubEntry>,
    /// Contents of the selected folder, shown in the right pane. `None` while that listing is in flight.
    peek: Option<Vec<HubEntry>>,
    peek_for: Option<String>,
    sort: (SortKey, bool),
    row: Option<String>,
    shown: preview::Shown,
    preview_gen: u64,
    /// `Some(true)` when this machine is the hub. `None` until the first-run choice.
    setup_hub: Option<bool>,
    hub_code: String,
    /// Settings save restarted the daemon; refresh the folder list when that finishes.
    after_save: bool,
}

#[derive(Debug, Clone)]
enum Message {
    Poll,
    Running(bool),
    Key(keyboard::Event),
    Show(Page),
    Server(String),
    Zenoh(String),
    PairPort(String),
    AnchorPath(usize, String),
    AnchorIgnore(usize, String),
    RemoveAnchor(usize),
    OpenAnchor(usize),
    OpenConflicts,
    NewAnchor(String),
    AddAnchor,
    PickAnchor,
    AnchorChosen(Option<std::path::PathBuf>),
    Code(String),
    PairLink(String),
    PairUser(String),
    PairPassword(String),
    TogglePassword,
    DismissPairAsk,
    Save,
    KeepHubCopy,
    DeleteHubCopy,
    CancelStop,
    Revert,
    Pair,
    SetupRole(bool),
    SetupBack,
    OpenHub,
    SetupFolder,
    SetupFolderChosen(Option<std::path::PathBuf>),
    SetupFinish,
    Toggle(bool),
    Refresh,
    Pick(String, String),
    Up,
    Jump(String),
    Enter(String),
    Select(String),
    Open(String),
    Sort(SortKey),
    Vim(bool),
    MarkdownSource(bool),
    Hub,
    Pointer(Point),
    Resize(iced::Size),
    PaneScroll(bool, f32, f32),
    PeekOpen(String),
    ContextMenu(String),
    CloseMenu,
    CopyPath(String),
    Mark,
    ClearMarks,
    PhaseHint,
    ToggleCrumbMenu,
    AskDelete,
    AskDeleteRow(String),
    CancelDelete,
    DoTrash,
    Purge,
    DeleteDone(Result<(), String>, Vec<Victim>, bool),
    ParentClick(String),
    ParentListed(u64, Result<Vec<HubEntry>, String>),
    PreviewReady(u64, Result<preview::Loaded, String>),
    PeekListed(u64, Result<Vec<HubEntry>, String>),
    Dismiss,
    Done(Result<String, String>),
    Listed(Result<Fetched, String>),
    CloseWindow(window::Id),
    Tray(tray::Command),
    Nop,
}

#[derive(Debug, Clone)]
struct Fetched {
    anchors: Option<Vec<HubAnchor>>,
    dir: Option<HubDir>,
}

impl App {
    fn boot() -> (Self, Task<Message>) {
        let (draft, blocked) = match config::load(&config::path()) {
            Ok(draft) => (draft, None),
            Err(error) => (Draft::default(), Some(error)),
        };
        let mut app = Self {
            theme: style::theme(),
            page: if config::needs_setup(&draft) {
                Page::Setup
            } else {
                Page::Browse
            },
            blocked,
            saved: draft.clone(),
            draft,
            new_anchor: String::new(),
            code: String::new(),
            pair_user: login_name(),
            pair_password: String::new(),
            pair_link: String::new(),
            pair_show: false,
            pair_ask: None,
            notice: None,
            running: false,
            paused: false,
            syncing: false,
            seen_conflicts: 0,
            conflicts_ready: false,
            window_id: None,
            tray: tray::install(),
            manager: service::detect(),
            busy: false,
            loading: true,
            list_error: None,
            hub: Vec::new(),
            level: BrowseLevel::Hub,
            parent_entries: None,
            parent_for: None,
            parent_gen: 0,
            menu: None,
            crumb_menu: None,
            marks: BTreeSet::new(),
            gone: BTreeSet::new(),
            vim: false,
            pending_g: false,
            select_first: false,
            confirm: None,
            stop_ask: None,
            cursor: Point::new(200.0, 200.0),
            window: iced::Size::new(1320.0, 760.0),
            middle_view: (0.0, 400.0),
            parent_view: (0.0, 400.0),
            selected: None,
            selected_path: String::new(),
            dir: String::new(),
            head: None,
            entries: Vec::new(),
            peek: None,
            peek_for: None,
            sort: (SortKey::Name, true),
            row: None,
            shown: preview::Shown::Off,
            preview_gen: 0,
            setup_hub: None,
            hub_code: String::new(),
            after_save: false,
        };
        match config::load_vim() {
            Ok(on) => app.vim = on,
            Err(error) => app.note(error, true),
        }
        let draft = app.saved.clone();
        let hidden = std::env::args().any(|arg| arg == "--tray");
        let open = if hidden {
            Task::none()
        } else {
            let (id, task) = window::open(window_settings());
            app.window_id = Some(id);
            task.map(|_| Message::Nop)
        };
        (
            app,
            Task::batch([
                open,
                Task::perform(
                    async { service::running(service::detect()) },
                    Message::Running,
                ),
                Task::perform(
                    async move { fetch(draft, true, None, String::new()) },
                    Message::Listed,
                ),
            ]),
        )
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Poll => {
                self.manager = service::detect();
                if let Some(status) = daemon::status() {
                    self.running = true;
                    self.paused = status.paused;
                    self.syncing = status.syncing;
                    if self.conflicts_ready && status.conflicts > self.seen_conflicts {
                        let added = status.conflicts - self.seen_conflicts;
                        notify_conflicts(added);
                        self.note(format!("{added} saved in ~/sinkd/_conflicts_/"), false);
                    }
                    self.seen_conflicts = status.conflicts;
                    self.conflicts_ready = true;
                    if let Some(tray) = &self.tray {
                        tray.set(tray_mode(&status), status.paused);
                    }
                } else {
                    self.running = service::running(self.manager);
                    self.syncing = false;
                    if let Some(tray) = &self.tray {
                        tray.set(tray::Mode::Offline, self.paused);
                    }
                }
                let stale = self.notice.as_ref().is_some_and(|notice| {
                    !notice.error && notice.at.elapsed() > Duration::from_secs(4)
                });
                if stale {
                    self.notice = None;
                }
                Task::none()
            }
            Message::Nop => Task::none(),
            Message::CloseWindow(id) => {
                self.window_id = None;
                window::close(id)
            }
            Message::Tray(tray::Command::Open) => self.show_window(false),
            Message::Tray(tray::Command::Pair) => self.show_window(true),
            Message::Tray(tray::Command::Pause) => {
                let line = if self.paused { "resume" } else { "pause" };
                let _ = daemon::command(line);
                Task::none()
            }
            Message::Tray(tray::Command::Stop) => {
                let _ = daemon::stop();
                self.running = false;
                self.syncing = false;
                Task::none()
            }
            Message::Tray(tray::Command::Quit) => iced::exit(),
            Message::Running(running) => {
                self.running = running;
                Task::none()
            }
            Message::Key(event) => self.shortcut(event),
            Message::Show(Page::Preview) => {
                if let Some(name) = self.row.clone() {
                    if self
                        .entries
                        .iter()
                        .any(|entry| entry.name == name && entry.dir)
                    {
                        return self.browse(Message::Enter(name));
                    }
                }
                self.page = Page::Preview;
                Task::none()
            }
            Message::Show(page) => {
                if page != Page::Settings && page != Page::Setup {
                    self.pair_show = false;
                }
                self.page = page;
                Task::none()
            }
            Message::Server(value) => {
                self.draft.server = value;
                Task::none()
            }
            Message::Zenoh(value) => {
                self.draft.zenoh_port = value;
                Task::none()
            }
            Message::PairPort(value) => {
                self.draft.pair_port = value;
                Task::none()
            }
            Message::AnchorPath(index, value) => {
                if let Some(anchor) = self.draft.anchors.get_mut(index) {
                    anchor.path = value;
                }
                Task::none()
            }
            Message::AnchorIgnore(index, value) => {
                if let Some(anchor) = self.draft.anchors.get_mut(index) {
                    anchor.ignore = value;
                }
                Task::none()
            }
            Message::RemoveAnchor(index) => {
                if index < self.draft.anchors.len() {
                    self.draft.anchors.remove(index);
                }
                Task::none()
            }
            Message::OpenAnchor(index) => {
                let Some(path) = self
                    .draft
                    .anchors
                    .get(index)
                    .map(|anchor| anchor.path.clone())
                else {
                    return Task::none();
                };
                open(path)
            }
            Message::OpenConflicts => {
                let path = sinkd_core::expand("~/sinkd/_conflicts_");
                let _ = std::fs::create_dir_all(&path);
                open(path.to_string_lossy().into_owned())
            }
            Message::NewAnchor(value) => {
                self.new_anchor = value;
                Task::none()
            }
            Message::AddAnchor => {
                let path = self.new_anchor.trim().to_string();
                if !path.is_empty() {
                    self.draft.anchors.push(AnchorDraft {
                        path,
                        ignore: String::new(),
                    });
                    self.new_anchor.clear();
                }
                Task::none()
            }
            Message::PickAnchor => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .set_title("Folder to keep in step")
                        .pick_folder()
                        .await
                        .map(|handle| handle.path().to_path_buf())
                },
                Message::AnchorChosen,
            ),
            Message::AnchorChosen(path) => {
                if let Some(path) = path {
                    let path = path.to_string_lossy().into_owned();
                    if !self.draft.anchors.iter().any(|anchor| anchor.path == path) {
                        self.draft.anchors.push(AnchorDraft {
                            path,
                            ignore: String::new(),
                        });
                    }
                    self.new_anchor.clear();
                }
                Task::none()
            }
            Message::Code(value) => {
                self.code = value;
                Task::none()
            }
            Message::PairLink(value) => {
                self.pair_link = value;
                Task::none()
            }
            Message::PairUser(value) => {
                self.pair_user = value;
                Task::none()
            }
            Message::PairPassword(value) => {
                self.pair_password = value;
                Task::none()
            }
            Message::TogglePassword => {
                self.pair_show = !self.pair_show;
                Task::none()
            }
            Message::DismissPairAsk => {
                self.pair_ask = None;
                Task::none()
            }
            Message::Save => self.save(),
            Message::KeepHubCopy => self.commit_save(false),
            Message::DeleteHubCopy => self.commit_save(true),
            Message::CancelStop => {
                self.stop_ask = None;
                Task::none()
            }
            Message::Revert => {
                self.draft = self.saved.clone();
                Task::none()
            }
            Message::Pair => self.pair(),
            Message::SetupRole(hub) => {
                self.setup_hub = Some(hub);
                if hub {
                    self.draft.server = "127.0.0.1".into();
                }
                if self.pair_user.trim().is_empty() {
                    self.pair_user = login_name();
                }
                if self.draft.anchors.is_empty() {
                    self.draft.anchors.push(config::AnchorDraft {
                        path: "~/sinkd".into(),
                        ignore: "/_conflicts_/".into(),
                    });
                }
                Task::none()
            }
            Message::SetupBack => {
                self.setup_hub = None;
                self.hub_code.clear();
                self.pair_show = false;
                Task::none()
            }
            Message::OpenHub => open_hub(),
            Message::SetupFolder => {
                let start = sinkd_core::expand("~/sinkd");
                Task::perform(
                    async move {
                        rfd::AsyncFileDialog::new()
                            .set_title("Folder to keep in step")
                            .set_directory(&start)
                            .pick_folder()
                            .await
                            .map(|handle| handle.path().to_path_buf())
                    },
                    Message::SetupFolderChosen,
                )
            }
            Message::SetupFolderChosen(path) => {
                if let Some(path) = path {
                    let path = path.to_string_lossy().into_owned();
                    if let Some(anchor) = self.draft.anchors.first_mut() {
                        anchor.path = path;
                    } else {
                        self.draft.anchors.push(AnchorDraft {
                            path,
                            ignore: String::new(),
                        });
                    }
                }
                Task::none()
            }
            Message::SetupFinish => self.finish_setup(),
            Message::Toggle(on) => {
                if self.busy {
                    return Task::none();
                }
                self.busy = true;
                self.running = on;
                let manager = self.manager;
                Task::perform(
                    async move { service::set(manager, on).map(|()| String::new()) },
                    Message::Done,
                )
            }
            Message::Pick(_, _) => {
                self.page = Page::Browse;
                self.browse(message)
            }
            Message::Hub => self.go_hub(),
            Message::Refresh => {
                if self.level == BrowseLevel::Hub {
                    if self.loading {
                        return Task::none();
                    }
                    self.loading = true;
                    let draft = self.saved.clone();
                    return Task::perform(
                        async move { fetch(draft, true, None, String::new()) },
                        Message::Listed,
                    );
                }
                self.browse(Message::Refresh)
            }
            Message::Up | Message::Jump(_) | Message::Enter(_) => self.browse(message),
            Message::Select(name) => {
                self.row = Some(name);
                self.menu = None;
                let reveal = self.reveal(false);
                let load = if self.level == BrowseLevel::Hub {
                    self.load_hub_peek()
                } else {
                    self.load_preview()
                };
                Task::batch([load, reveal])
            }
            Message::PeekOpen(name) => self.open_peek(name),
            Message::ParentClick(name) => self.parent_click(name),
            Message::AskDelete => self.ask_delete(None),
            Message::AskDeleteRow(name) => self.ask_delete(Some(name)),
            Message::CancelDelete => {
                self.confirm = None;
                Task::none()
            }
            Message::DoTrash => self.run_delete(false),
            Message::Purge => self.purge(),
            Message::DeleteDone(result, victims, permanent) => match result {
                Ok(()) => {
                    let count = victims.len();
                    self.advance_after_delete(&victims);
                    self.hide_deleted(&victims);
                    for victim in &victims {
                        self.marks.remove(&(victim.key.clone(), victim.rel.clone()));
                    }
                    self.note(
                        if permanent {
                            format!(
                                "Deleted {count} {}",
                                if count == 1 { "item" } else { "items" }
                            )
                        } else {
                            format!(
                                "Moved {count} {} to the trash",
                                if count == 1 { "item" } else { "items" }
                            )
                        },
                        false,
                    );
                    self.update(Message::Refresh)
                }
                Err(error) => {
                    self.note(error, true);
                    Task::none()
                }
            },
            Message::Pointer(point) => {
                self.cursor = point;
                Task::none()
            }
            Message::Resize(size) => {
                self.window = size;
                Task::none()
            }
            Message::PaneScroll(parent, y, height) => {
                if parent {
                    self.parent_view = (y, height);
                } else {
                    self.middle_view = (y, height);
                }
                Task::none()
            }
            Message::ContextMenu(name) => {
                self.crumb_menu = None;
                self.row = Some(name.clone());
                self.menu = Some(ContextMenu {
                    name,
                    at: self.cursor,
                });
                let reveal = self.reveal(false);
                let load = if self.level == BrowseLevel::Hub {
                    self.load_hub_peek()
                } else {
                    self.load_preview()
                };
                Task::batch([load, reveal])
            }
            Message::CloseMenu => {
                self.menu = None;
                self.crumb_menu = None;
                Task::none()
            }
            Message::CopyPath(name) => {
                self.menu = None;
                let path = self.hub_path(&name);
                self.note(format!("Copied {path}"), false);
                clipboard::write(path)
            }
            Message::ToggleCrumbMenu => {
                if self.crumb_menu.is_some() {
                    self.crumb_menu = None;
                } else {
                    self.crumb_menu = Some(self.hidden_crumbs());
                }
                Task::none()
            }
            Message::Mark => self.toggle_mark(),
            Message::ClearMarks => {
                self.marks.clear();
                Task::none()
            }
            Message::PhaseHint => {
                self.note("Coming in the next phase", false);
                Task::none()
            }
            Message::Vim(on) => {
                self.vim = on;
                if let Err(error) = config::save_vim(on) {
                    self.note(error, true);
                }
                Task::none()
            }
            Message::Open(name) => match self.local(Some(&name)) {
                Some(path) => open(path),
                None => {
                    self.note(format!("{name} is not on this machine"), true);
                    Task::none()
                }
            },
            Message::MarkdownSource(source) => {
                if let preview::Shown::Markdown { source: shown, .. } = &mut self.shown {
                    *shown = source;
                }
                Task::none()
            }
            Message::ParentListed(gen, result) => {
                if gen != self.parent_gen {
                    return Task::none();
                }
                self.parent_entries = Some(match result {
                    Ok(mut entries) => {
                        sort_entries(&mut entries, self.sort.0, self.sort.1);
                        if let Some(key) = self.selected.clone() {
                            self.without_gone(&mut entries, &key, parent(&self.dir).unwrap_or(""));
                        }
                        entries
                    }
                    Err(_) => Vec::new(),
                });
                self.reveal(true)
            }
            Message::PeekListed(gen, result) => {
                if gen != self.preview_gen {
                    return Task::none();
                }
                self.peek = Some(match result {
                    Ok(mut entries) => {
                        sort_entries(&mut entries, self.sort.0, self.sort.1);
                        let dir = if self.level == BrowseLevel::Hub {
                            String::new()
                        } else {
                            self.peek_for
                                .as_deref()
                                .map(|name| preview::rel(&self.dir, name))
                                .unwrap_or_default()
                        };
                        let key = if self.level == BrowseLevel::Hub {
                            self.peek_for.clone().unwrap_or_default()
                        } else {
                            self.selected.clone().unwrap_or_default()
                        };
                        self.without_gone(&mut entries, &key, &dir);
                        entries
                    }
                    Err(error) => {
                        self.note(error, true);
                        Vec::new()
                    }
                });
                Task::none()
            }
            Message::PreviewReady(gen, result) => {
                if gen != self.preview_gen {
                    return Task::none();
                }
                self.shown = match result {
                    Ok(loaded) => preview::Shown::from_loaded(loaded),
                    Err(error) => preview::Shown::Note {
                        title: "No preview".into(),
                        detail: error,
                    },
                };
                Task::none()
            }
            Message::Sort(key) => {
                self.sort = if self.sort.0 == key {
                    (key, !self.sort.1)
                } else {
                    (key, true)
                };
                sort_entries(&mut self.entries, self.sort.0, self.sort.1);
                Task::none()
            }
            Message::Dismiss => {
                self.notice = None;
                Task::none()
            }
            Message::Done(result) => {
                self.busy = false;
                let ok = result.is_ok();
                match result {
                    Ok(note) if note.is_empty() => {}
                    Ok(note)
                        if self.page == Page::Setup
                            && self.setup_hub == Some(true)
                            && note.len() == 6
                            && note.bytes().all(|b| b.is_ascii_digit()) =>
                    {
                        self.hub_code = note;
                        self.note(
                            "Hub is running. Create the administrator account on the hub page.",
                            false,
                        );
                    }
                    Ok(note) => self.note(note, false),
                    Err(error) if error == "name is taken" => {
                        self.pair_ask = Some(
                            "That username is already on the hub. Enter a different username."
                                .into(),
                        );
                    }
                    Err(error) => self.note(error, true),
                }
                self.running = service::running(self.manager);
                if self.page == Page::Setup && ok {
                    if let Ok(draft) = config::load(&config::path()) {
                        self.saved = draft.clone();
                        self.draft = draft;
                    }
                }
                if self.page == Page::Setup && self.setup_hub == Some(false) && self.running {
                    self.page = Page::Browse;
                }
                if ok && self.after_save {
                    self.after_save = false;
                    self.reload_roots()
                } else {
                    self.after_save = false;
                    Task::none()
                }
            }
            Message::Listed(result) => {
                self.loading = false;
                let fetched = match result {
                    Ok(fetched) => fetched,
                    Err(error) => {
                        self.select_first = false;
                        self.list_error = Some(error);
                        return Task::none();
                    }
                };
                self.list_error = None;
                if let Some(anchors) = fetched.anchors {
                    let keys: BTreeSet<_> =
                        anchors.iter().map(|anchor| anchor.key.clone()).collect();
                    self.gone
                        .retain(|(key, rel)| !rel.is_empty() || keys.contains(key));
                    self.hub = anchors;
                    self.hub
                        .retain(|anchor| !self.gone.contains(&(anchor.key.clone(), String::new())));
                    let gone = self
                        .selected
                        .as_ref()
                        .is_some_and(|key| !self.hub.iter().any(|anchor| &anchor.key == key));
                    if gone {
                        self.selected = None;
                        self.selected_path.clear();
                        self.dir.clear();
                        self.head = None;
                        self.entries.clear();
                    }
                }
                if let Some(dir) = fetched.dir {
                    self.head = Some(dir.head);
                    let names: Vec<_> =
                        dir.entries.iter().map(|entry| entry.name.clone()).collect();
                    let here = self.dir.clone();
                    if let Some(key) = self.selected.clone() {
                        self.release_gone(&key, &here, &names);
                    }
                    self.entries = dir.entries;
                    sort_entries(&mut self.entries, self.sort.0, self.sort.1);
                    if let Some(key) = self.selected.clone() {
                        let here = self.dir.clone();
                        drop_hidden(&self.gone, &mut self.entries, &key, &here);
                    }
                    let kept = self
                        .row
                        .as_ref()
                        .is_some_and(|row| self.entries.iter().any(|entry| &entry.name == row));
                    if !kept {
                        self.row = None;
                    }
                    if self.select_first {
                        self.select_first = false;
                        if self.row.is_none() {
                            self.row = self.entries.first().map(|entry| entry.name.clone());
                        }
                    }
                } else {
                    self.select_first = false;
                }
                let follow = if self.level == BrowseLevel::Hub {
                    Task::batch([self.load_hub_peek(), self.reveal(false)])
                } else {
                    Task::batch([self.load_preview(), self.load_parent(), self.reveal(false)])
                };
                match (&self.selected, self.hub.first()) {
                    (None, Some(first)) if self.level == BrowseLevel::Anchor => {
                        let pick = Message::Pick(first.key.clone(), first.path.clone());
                        Task::batch([self.browse(pick), follow])
                    }
                    _ => follow,
                }
            }
        }
    }

    pub(crate) fn marked_entry(&self, name: &str) -> bool {
        self.mark_id(name)
            .is_some_and(|id| self.marks.contains(&id))
    }

    pub(crate) fn marked_hub_anchor(&self, key: &str) -> bool {
        self.marks.contains(&(key.to_string(), String::new()))
    }

    fn mark_id(&self, name: &str) -> Option<(String, String)> {
        let key = self.selected.clone()?;
        let rel = child(&self.dir, name);
        Some((key, rel))
    }

    fn hub_path(&self, name: &str) -> String {
        if self.level == BrowseLevel::Hub {
            return self
                .hub
                .iter()
                .find(|anchor| anchor.key == name)
                .map(|anchor| anchor.path.clone())
                .unwrap_or_else(|| name.to_string());
        }
        let mut path = self.selected_path.clone();
        if !self.dir.is_empty() {
            path.push('/');
            path.push_str(&self.dir);
        }
        path.push('/');
        path.push_str(name);
        path
    }

    fn hidden_crumbs(&self) -> Vec<(String, String)> {
        if self.level != BrowseLevel::Anchor || self.selected_path.is_empty() {
            return Vec::new();
        }
        let trail = local_crumbs(&self.selected_path, &self.dir);
        match collapse_trail(trail, crumb_head(&self.selected_path)) {
            CrumbTrail::Collapsed { hidden, .. } => hidden,
            _ => Vec::new(),
        }
    }

    fn toggle_mark(&mut self) -> Task<Message> {
        if self.level == BrowseLevel::Hub {
            let Some(key) = self.row.clone() else {
                return Task::none();
            };
            let id = (key, String::new());
            if self.marks.contains(&id) {
                self.marks.remove(&id);
            } else {
                self.marks.insert(id);
            }
            return Task::none();
        }
        let Some(name) = self.row.clone() else {
            return Task::none();
        };
        let Some(id) = self.mark_id(&name) else {
            return Task::none();
        };
        if self.marks.contains(&id) {
            self.marks.remove(&id);
        } else {
            self.marks.insert(id);
        }
        Task::none()
    }

    fn reload_roots(&mut self) -> Task<Message> {
        self.hub.clear();
        self.loading = false;
        self.show_hub(None)
    }

    fn go_hub(&mut self) -> Task<Message> {
        self.show_hub(self.selected.clone())
    }

    fn show_hub(&mut self, row: Option<String>) -> Task<Message> {
        self.level = BrowseLevel::Hub;
        self.menu = None;
        self.crumb_menu = None;
        self.selected = None;
        self.selected_path.clear();
        self.dir.clear();
        self.head = None;
        self.entries.clear();
        self.parent_entries = None;
        self.parent_for = None;
        self.row = row
            .filter(|key| self.hub.iter().any(|anchor| &anchor.key == key))
            .or_else(|| self.hub.first().map(|anchor| anchor.key.clone()));
        let peek = self.load_hub_peek();
        if self.hub.is_empty() && !self.loading {
            Task::batch([peek, self.update(Message::Refresh)])
        } else {
            peek
        }
    }

    /// A left-pane row that is not the folder currently open. Show the parent in the center with this row selected, and preview it on the right.
    fn parent_click(&mut self, id: String) -> Task<Message> {
        if self.dir.is_empty() {
            return self.show_hub(Some(id));
        }
        if base_name(&self.dir) == id {
            return self.browse(Message::Up);
        }
        if self.loading {
            return Task::none();
        }
        let parent_dir = parent(&self.dir).unwrap_or("").to_string();
        self.peek = None;
        self.peek_for = None;
        self.menu = None;
        self.crumb_menu = None;
        self.dir = parent_dir;
        self.row = Some(id);
        self.loading = true;
        let draft = self.saved.clone();
        let key = self.selected.clone();
        let dir = self.dir.clone();
        Task::perform(
            async move { fetch(draft, false, key, dir) },
            Message::Listed,
        )
    }

    fn load_hub_peek(&mut self) -> Task<Message> {
        let Some(key) = self.row.clone() else {
            self.peek = None;
            self.peek_for = None;
            self.shown = preview::Shown::Off;
            return Task::none();
        };
        self.preview_gen = self.preview_gen.wrapping_add(1);
        let gen = self.preview_gen;
        self.peek = None;
        self.peek_for = Some(key.clone());
        self.shown = preview::Shown::Off;
        let draft = self.saved.clone();
        Task::perform(
            async move {
                fetch(draft, false, Some(key), String::new()).and_then(|fetched| {
                    fetched
                        .dir
                        .map(|dir| dir.entries)
                        .ok_or_else(|| "missing listing".to_string())
                })
            },
            move |result| Message::PeekListed(gen, result),
        )
    }

    fn load_parent(&mut self) -> Task<Message> {
        if self.level != BrowseLevel::Anchor || self.selected.is_none() {
            return Task::none();
        }
        if self.dir.is_empty() {
            self.parent_entries = None;
            self.parent_for = None;
            return Task::none();
        }
        let Some(parent_dir) = parent(&self.dir).map(str::to_string) else {
            return Task::none();
        };
        self.parent_gen = self.parent_gen.wrapping_add(1);
        let gen = self.parent_gen;
        self.parent_for = Some(parent_dir.clone());
        let draft = self.saved.clone();
        let key = self.selected.clone();
        Task::perform(
            async move {
                fetch(draft, false, key, parent_dir).and_then(|fetched| {
                    fetched
                        .dir
                        .map(|dir| dir.entries)
                        .ok_or_else(|| "missing listing".to_string())
                })
            },
            move |result| Message::ParentListed(gen, result),
        )
    }

    fn open_peek(&mut self, name: String) -> Task<Message> {
        if self.loading {
            return Task::none();
        }
        let is_dir = self
            .peek
            .as_ref()
            .and_then(|entries| entries.iter().find(|entry| entry.name == name))
            .is_some_and(|entry| entry.dir);
        if self.level == BrowseLevel::Hub {
            let Some(anchor) = self
                .hub
                .iter()
                .find(|anchor| Some(&anchor.key) == self.row.as_ref())
                .cloned()
            else {
                return Task::none();
            };
            self.level = BrowseLevel::Anchor;
            self.selected = Some(anchor.key);
            self.selected_path = anchor.path;
            self.dir = if is_dir { name.clone() } else { String::new() };
            self.row = if is_dir { None } else { Some(name) };
        } else {
            let Some(folder) = self.row.clone() else {
                return Task::none();
            };
            let into = child(&self.dir, &folder);
            if is_dir {
                self.dir = child(&into, &name);
                self.row = None;
            } else {
                self.dir = into;
                self.row = Some(name);
            }
        }
        self.browse(Message::Refresh)
    }

    fn reveal(&mut self, parent: bool) -> Task<Message> {
        let index = if parent {
            let name = base_name(&self.dir);
            self.parent_entries
                .as_ref()
                .and_then(|entries| entries.iter().position(|entry| entry.name == name))
        } else if self.level == BrowseLevel::Hub {
            self.hub
                .iter()
                .position(|anchor| Some(&anchor.key) == self.row.as_ref())
        } else {
            self.entries
                .iter()
                .position(|entry| Some(&entry.name) == self.row.as_ref())
        };
        let Some(index) = index else {
            return Task::none();
        };
        let (offset, height) = if parent {
            self.parent_view
        } else {
            self.middle_view
        };
        let top = index as f32 * pane::ROW_H;
        let bottom = top + pane::ROW_H;
        let margin = 4.0;
        let y = if top < offset + margin {
            (top - margin).max(0.0)
        } else if height > 0.0 && bottom > offset + height - margin {
            (bottom - height + margin).max(0.0)
        } else {
            return Task::none();
        };
        if parent {
            self.parent_view.0 = y;
        } else {
            self.middle_view.0 = y;
        }
        let id = if parent {
            pane::id_parent()
        } else {
            pane::id_middle()
        };
        iced::widget::operation::scroll_to(
            id,
            iced::widget::operation::AbsoluteOffset { x: 0.0, y },
        )
    }

    pub(crate) fn can_delete(&self) -> bool {
        !self.victims().is_empty()
    }

    /// Right-click: an unmarked row deletes that row. A marked row deletes every local mark.
    pub(crate) fn can_delete_row(&self, id: &str) -> bool {
        let marked = if self.level == BrowseLevel::Hub {
            self.marked_hub_anchor(id)
        } else {
            self.marked_entry(id)
        };
        if marked {
            self.can_delete()
        } else {
            self.victim_one(id).is_some()
        }
    }

    fn ask_delete(&mut self, only: Option<String>) -> Task<Message> {
        if self.level == BrowseLevel::Hub {
            let key = only.clone().or_else(|| self.row.clone());
            if let Some(key) = key {
                if let Some(anchor) = self.hub.iter().find(|anchor| anchor.key == key) {
                    let path = anchor.path.clone();
                    self.draft.anchors.retain(|anchor| anchor.path != path);
                    self.note(format!("Stop syncing {path}. Save to apply."), false);
                }
            }
            self.menu = None;
            return Task::none();
        }
        let marked = only.as_ref().is_some_and(|id| {
            if self.level == BrowseLevel::Hub {
                self.marked_hub_anchor(id)
            } else {
                self.marked_entry(id)
            }
        });
        let victims = if only.is_some() && !marked {
            only.as_deref()
                .and_then(|id| self.victim_one(id))
                .into_iter()
                .collect()
        } else {
            self.victims()
        };
        self.menu = None;
        self.crumb_menu = None;
        if victims.is_empty() {
            return Task::none();
        }
        self.confirm = Some(victims);
        Task::none()
    }

    fn purge(&mut self) -> Task<Message> {
        let victims = self.confirm.take().unwrap_or_else(|| self.victims());
        self.menu = None;
        self.remove_victims(victims, true)
    }

    fn run_delete(&mut self, permanent: bool) -> Task<Message> {
        let Some(victims) = self.confirm.take() else {
            return Task::none();
        };
        self.remove_victims(victims, permanent)
    }

    fn remove_victims(&mut self, victims: Vec<Victim>, permanent: bool) -> Task<Message> {
        if victims.is_empty() {
            return Task::none();
        }
        Task::perform(
            async move {
                let result = if permanent {
                    purge_paths(&victims)
                } else {
                    trash_paths(&victims)
                };
                (result, victims, permanent)
            },
            |(result, victims, permanent)| Message::DeleteDone(result, victims, permanent),
        )
    }

    fn victims(&self) -> Vec<Victim> {
        if !self.marks.is_empty() {
            return self
                .marks
                .iter()
                .filter_map(|(key, rel)| self.victim_at(key, rel))
                .collect();
        }
        self.row
            .as_deref()
            .and_then(|id| self.victim_one(id))
            .into_iter()
            .collect()
    }

    fn victim_one(&self, id: &str) -> Option<Victim> {
        if self.level == BrowseLevel::Hub {
            let anchor = self.hub.iter().find(|anchor| anchor.key == id)?;
            return self.victim_at(&anchor.key, "");
        }
        let key = self.selected.as_deref()?;
        self.victim_at(key, &preview::rel(&self.dir, id))
    }

    fn victim_at(&self, key: &str, rel: &str) -> Option<Victim> {
        let anchor = self.hub.iter().find(|anchor| anchor.key == key)?;
        let path = if rel.is_empty() {
            std::path::PathBuf::from(&anchor.path)
        } else {
            std::path::Path::new(&anchor.path).join(rel)
        };
        if !path.exists() {
            return None;
        }
        let name = if rel.is_empty() {
            base_name(&anchor.path).to_string()
        } else {
            base_name(rel).to_string()
        };
        Some(Victim {
            key: key.to_string(),
            rel: rel.to_string(),
            name,
            path,
        })
    }

    fn hide_deleted(&mut self, victims: &[Victim]) {
        for victim in victims {
            self.gone.insert((victim.key.clone(), victim.rel.clone()));
        }
        if let Some(key) = self.selected.clone() {
            drop_hidden(&self.gone, &mut self.entries, &key, &self.dir);
            let parent_dir = parent(&self.dir).unwrap_or("").to_string();
            if let Some(entries) = &mut self.parent_entries {
                drop_hidden(&self.gone, entries, &key, &parent_dir);
            }
        }
        let peek_key = if self.level == BrowseLevel::Hub {
            self.peek_for.clone().unwrap_or_default()
        } else {
            self.selected.clone().unwrap_or_default()
        };
        let peek_dir = if self.level == BrowseLevel::Hub {
            String::new()
        } else {
            self.peek_for
                .as_deref()
                .map(|name| preview::rel(&self.dir, name))
                .unwrap_or_default()
        };
        if let Some(entries) = &mut self.peek {
            drop_hidden(&self.gone, entries, &peek_key, &peek_dir);
        }
        self.hub
            .retain(|anchor| !self.gone.contains(&(anchor.key.clone(), String::new())));
    }

    fn without_gone(&self, entries: &mut Vec<HubEntry>, key: &str, dir: &str) {
        drop_hidden(&self.gone, entries, key, dir);
    }

    /// Drop a hidden path once the hub listing no longer contains it, so a later copy can show up.
    fn release_gone(&mut self, key: &str, dir: &str, names: &[String]) {
        let present: BTreeSet<String> = names.iter().map(|name| preview::rel(dir, name)).collect();
        self.gone.retain(|(gone_key, rel)| {
            if gone_key != key || rel.is_empty() || parent(rel).unwrap_or("") != dir {
                return true;
            }
            present.contains(rel)
        });
    }

    fn advance_after_delete(&mut self, victims: &[Victim]) {
        let doomed: BTreeSet<_> = victims
            .iter()
            .map(|victim| (victim.key.clone(), victim.rel.clone()))
            .collect();
        let ids: Vec<String> = if self.level == BrowseLevel::Hub {
            self.hub.iter().map(|anchor| anchor.key.clone()).collect()
        } else {
            self.entries
                .iter()
                .map(|entry| entry.name.clone())
                .collect()
        };
        let mark = |id: &str| -> (String, String) {
            if self.level == BrowseLevel::Hub {
                (id.to_string(), String::new())
            } else {
                (
                    self.selected.clone().unwrap_or_default(),
                    preview::rel(&self.dir, id),
                )
            }
        };
        let Some(current) = self.row.clone() else {
            return;
        };
        if !doomed.contains(&mark(&current)) {
            return;
        }
        let at = ids.iter().position(|id| id == &current).unwrap_or(0);
        self.row = ids
            .iter()
            .skip(at + 1)
            .chain(ids.iter().take(at).rev())
            .find(|id| !doomed.contains(&mark(id)))
            .cloned();
    }

    fn note(&mut self, text: impl Into<String>, error: bool) {
        self.notice = Some(Notice {
            text: text.into(),
            error,
            at: Instant::now(),
        });
    }

    /// The local copy of the current folder, or of an entry in it, if this machine has one.
    fn local(&self, name: Option<&str>) -> Option<String> {
        if self.selected_path.is_empty() {
            return None;
        }
        let mut path = Path::new(&self.selected_path).join(&self.dir);
        if let Some(name) = name {
            path.push(name);
        }
        path.exists().then(|| path.to_string_lossy().into_owned())
    }

    fn shortcut(&mut self, event: keyboard::Event) -> Task<Message> {
        let keyboard::Event::KeyPressed { key, modifiers, .. } = event else {
            return Task::none();
        };
        let command = modifiers.command();
        let plain = modifiers == Modifiers::default();
        if self.vim && self.page == Page::Browse && plain {
            if let Key::Character(ch) = key.as_ref() {
                match ch {
                    "j" => return self.vim_step(1),
                    "k" => return self.vim_step(-1),
                    "h" => {
                        if self.level == BrowseLevel::Anchor && self.dir.is_empty() {
                            return self.go_hub();
                        }
                        return self.browse(Message::Up);
                    }
                    "l" => return self.vim_right(),
                    "g" => {
                        if self.pending_g {
                            self.pending_g = false;
                            return self.vim_jump(true);
                        }
                        self.pending_g = true;
                        return Task::none();
                    }
                    "G" => return self.vim_jump(false),
                    "d" => return self.ask_delete(None),
                    "y" | "x" | "p" => return self.update(Message::PhaseHint),
                    _ => self.pending_g = false,
                }
            }
        } else {
            self.pending_g = false;
        }
        match (key.as_ref(), self.page) {
            (Key::Named(Named::F5), _) => self.update(Message::Refresh),
            (Key::Character("r"), _) if command => self.update(Message::Refresh),
            (Key::Character(","), _) if command => {
                self.page = Page::Settings;
                Task::none()
            }
            (Key::Named(Named::Escape), Page::Browse) => {
                if self.confirm.is_some() {
                    self.confirm = None;
                    return Task::none();
                }
                if !self.marks.is_empty() {
                    return self.update(Message::ClearMarks);
                }
                if self.menu.is_some() {
                    return self.update(Message::CloseMenu);
                }
                if self.crumb_menu.is_some() {
                    self.crumb_menu = None;
                    return Task::none();
                }
                Task::none()
            }
            (Key::Named(Named::Tab), Page::Settings | Page::Setup) => {
                if modifiers.shift() {
                    iced::widget::operation::focus_previous()
                } else {
                    iced::widget::operation::focus_next()
                }
            }
            (Key::Named(Named::Escape), Page::Settings | Page::Setup | Page::Preview) => {
                if self.pair_ask.is_some() {
                    self.pair_ask = None;
                    return Task::none();
                }
                if self.stop_ask.is_some() {
                    self.stop_ask = None;
                    return Task::none();
                }
                if self.page == Page::Setup {
                    return Task::none();
                }
                self.page = Page::Browse;
                self.pair_show = false;
                Task::none()
            }
            (Key::Named(Named::Delete), Page::Browse) if modifiers.shift() => {
                self.note(
                    "Shift+Delete erases the file. It does not go to the trash.",
                    true,
                );
                self.update(Message::Purge)
            }
            (Key::Named(Named::Delete), Page::Browse) => self.ask_delete(None),
            (Key::Named(Named::Space), Page::Browse) if self.vim => self.update(Message::Mark),
            (Key::Character("s"), Page::Settings) if command => self.save(),
            (Key::Named(Named::Backspace), Page::Browse) => {
                if self.level == BrowseLevel::Anchor && self.dir.is_empty() {
                    self.go_hub()
                } else {
                    self.browse(Message::Up)
                }
            }
            (Key::Named(Named::ArrowUp), Page::Browse) if modifiers == Modifiers::ALT => {
                self.browse(Message::Up)
            }
            (Key::Named(Named::ArrowUp), Page::Browse) => {
                if self.level == BrowseLevel::Hub {
                    self.step_hub(-1);
                    Task::batch([self.load_hub_peek(), self.reveal(false)])
                } else {
                    self.step(-1);
                    Task::batch([self.load_preview(), self.reveal(false)])
                }
            }
            (Key::Named(Named::ArrowDown), Page::Browse) => {
                if self.level == BrowseLevel::Hub {
                    self.step_hub(1);
                    Task::batch([self.load_hub_peek(), self.reveal(false)])
                } else {
                    self.step(1);
                    Task::batch([self.load_preview(), self.reveal(false)])
                }
            }
            (Key::Named(Named::Enter), Page::Browse) if self.vim => self.open_selected(),
            (Key::Named(Named::Enter), Page::Browse) => self.activate(),
            _ => Task::none(),
        }
    }

    fn vim_step(&mut self, by: isize) -> Task<Message> {
        if self.level == BrowseLevel::Hub {
            self.step_hub(by);
            return Task::batch([self.load_hub_peek(), self.reveal(false)]);
        }
        self.step(by);
        Task::batch([self.load_preview(), self.reveal(false)])
    }

    fn step_hub(&mut self, by: isize) {
        if self.hub.is_empty() {
            return;
        }
        let at = self
            .row
            .as_ref()
            .and_then(|row| self.hub.iter().position(|anchor| &anchor.key == row));
        let next = match at {
            None if by > 0 => 0,
            None => self.hub.len() - 1,
            Some(at) => at.saturating_add_signed(by).min(self.hub.len() - 1),
        };
        self.row = Some(self.hub[next].key.clone());
    }

    fn vim_jump(&mut self, first: bool) -> Task<Message> {
        if self.level == BrowseLevel::Hub {
            self.row = if first {
                self.hub.first().map(|a| a.key.clone())
            } else {
                self.hub.last().map(|a| a.key.clone())
            };
            return Task::batch([self.load_hub_peek(), self.reveal(false)]);
        }
        if self.entries.is_empty() {
            return Task::none();
        }
        self.row = if first {
            Some(self.entries[0].name.clone())
        } else {
            Some(self.entries[self.entries.len() - 1].name.clone())
        };
        Task::batch([self.load_preview(), self.reveal(false)])
    }

    /// `l` moves into a folder. A file is already as far right as the columns go.
    fn vim_right(&mut self) -> Task<Message> {
        if self.level == BrowseLevel::Hub {
            let Some(key) = self.row.clone() else {
                return Task::none();
            };
            let Some(anchor) = self.hub.iter().find(|a| a.key == key) else {
                return Task::none();
            };
            if self.loading {
                return Task::none();
            }
            self.select_first = true;
            return self.update(Message::Pick(anchor.key.clone(), anchor.path.clone()));
        }
        let Some(name) = self.row.clone() else {
            return Task::none();
        };
        let Some(entry) = self.entries.iter().find(|e| e.name == name).cloned() else {
            return Task::none();
        };
        if !entry.dir || self.loading {
            return Task::none();
        }
        self.select_first = true;
        self.browse(Message::Enter(entry.name))
    }

    /// Enter opens the local file or folder. It does not move the columns.
    fn open_selected(&mut self) -> Task<Message> {
        if self.level == BrowseLevel::Hub {
            let Some(key) = self.row.clone() else {
                return Task::none();
            };
            let Some(path) = self
                .hub
                .iter()
                .find(|anchor| anchor.key == key)
                .map(|anchor| anchor.path.clone())
            else {
                return Task::none();
            };
            if std::path::Path::new(&path).exists() {
                return open(path);
            }
            self.note(format!("{path} is not on this machine"), true);
            return Task::none();
        }
        let Some(name) = self.row.clone() else {
            return Task::none();
        };
        self.update(Message::Open(name))
    }

    /// Without vim keys, Enter still walks into a folder and opens a file.
    fn activate(&mut self) -> Task<Message> {
        let into_folder = self.level == BrowseLevel::Hub
            || self
                .row
                .as_ref()
                .and_then(|name| self.entries.iter().find(|entry| &entry.name == name))
                .is_some_and(|entry| entry.dir);
        if into_folder {
            self.vim_right()
        } else {
            self.open_selected()
        }
    }

    /// Move the row selection by one, clamped to the list.
    fn step(&mut self, by: isize) {
        if self.level == BrowseLevel::Hub {
            self.step_hub(by);
            return;
        }
        if self.entries.is_empty() {
            return;
        }
        let at = self
            .row
            .as_ref()
            .and_then(|row| self.entries.iter().position(|entry| &entry.name == row));
        let next = match at {
            None if by > 0 => 0,
            None => self.entries.len() - 1,
            Some(at) => at.saturating_add_signed(by).min(self.entries.len() - 1),
        };
        self.row = Some(self.entries[next].name.clone());
    }

    fn save(&mut self) -> Task<Message> {
        if self.busy {
            return Task::none();
        }
        if let Some(error) = &self.blocked {
            let error = error.clone();
            self.note(error, true);
            return Task::none();
        }
        self.take_pending();
        let stopped = stopped_folders(&self.saved, &self.draft);
        if !stopped.is_empty() {
            self.stop_ask = Some(stopped);
            return Task::none();
        }
        self.commit_save(false)
    }

    fn commit_save(&mut self, delete_hub: bool) -> Task<Message> {
        let stopped = self.stop_ask.take().unwrap_or_default();
        if let Ok(disk) = config::load(&config::path()) {
            if disk != self.saved {
                self.draft = config::rebase(&disk, &self.saved, &self.draft);
                self.saved = disk;
                self.note(
                    "The config file changed outside this window. Check the list, then save again.",
                    true,
                );
                return Task::none();
            }
        }
        if let Err(error) = config::save(&config::path(), &self.draft) {
            self.note(error, true);
            return Task::none();
        }
        self.saved = self.draft.clone();
        let running = service::running(self.manager);
        self.running = running;
        let manager = self.manager;
        if running {
            self.busy = true;
            self.after_save = true;
            self.note("Saved, restarting sinkd so the new anchors apply", false);
        } else {
            self.note("Settings saved", false);
        }
        let reload = if running {
            Task::none()
        } else {
            self.reload_roots()
        };
        Task::batch([
            reload,
            Task::perform(
                async move {
                    let hub = if stopped.is_empty() {
                        Ok(())
                    } else {
                        drop_stopped(&stopped, delete_hub)
                    };
                    if running {
                        service::restart(manager)?;
                    }
                    hub?;
                    Ok(if running {
                        "Saved and restarted sinkd".into()
                    } else {
                        "Settings saved".into()
                    })
                },
                Message::Done,
            ),
        ])
    }

    fn take_pending(&mut self) {
        let path = self.new_anchor.trim().to_string();
        if !path.is_empty()
            && !self
                .draft
                .anchors
                .iter()
                .any(|anchor| same_folder(&anchor.path, &path))
        {
            self.draft.anchors.push(AnchorDraft {
                path,
                ignore: String::new(),
            });
        }
        self.new_anchor.clear();
    }

    fn show_window(&mut self, pair: bool) -> Task<Message> {
        if pair {
            self.page = Page::Settings;
        }
        if self.window_id.is_some() {
            return Task::none();
        }
        let (id, task) = window::open(window_settings());
        self.window_id = Some(id);
        task.map(|_| Message::Nop)
    }

    fn finish_setup(&mut self) -> Task<Message> {
        if self.busy {
            return Task::none();
        }
        let Some(hub) = self.setup_hub else {
            return Task::none();
        };
        if self.draft.anchors.is_empty() {
            self.draft.anchors.push(config::AnchorDraft {
                path: "~/sinkd".into(),
                ignore: "/_conflicts_/".into(),
            });
        }
        if self.pair_user.trim().is_empty() {
            self.pair_ask = Some("Enter a username to pair.".into());
            return Task::none();
        }
        let link = pair_link(&self.pair_link, &self.code);
        let code = self.code.trim().to_string();
        if !hub && link.is_none() && code.is_empty() {
            self.note("Paste a server link, or enter the pair code.", true);
            return Task::none();
        }
        let user = Some(self.pair_user.trim().to_string());
        let password = empty_none(&self.pair_password);
        if password.as_ref().is_none_or(|password| password.len() < 8) {
            self.note("Password must be at least 8 characters", true);
            return Task::none();
        }
        self.busy = true;
        let mut draft_after = self.draft.clone();
        if hub {
            draft_after.server = "127.0.0.1".into();
        } else if let Some(link) = &link {
            match sinkd_client::parse_pair_target(link, 7449, None) {
                Ok((host, _, _)) => draft_after.server = host,
                Err(error) => {
                    self.busy = false;
                    self.note(error, true);
                    return Task::none();
                }
            }
        } else {
            draft_after.server = "127.0.0.1".into();
        }
        let manager = self.manager;
        Task::perform(
            async move {
                if hub {
                    let root = std::env::var_os("HOME")
                        .map(std::path::PathBuf::from)
                        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
                        .join("sinkd-data");
                    daemon::start_hub(&root.to_string_lossy())?;
                    let pair_code = daemon::pair_local(user, password)?;
                    config::save(&config::path(), &draft_after)?;
                    service::set(manager, true)?;
                    Ok(pair_code)
                } else {
                    if let Some(link) = link {
                        daemon::pair_host(&link, None, None, user, password, None)?;
                    } else {
                        daemon::pair_host("127.0.0.1", Some(code), None, user, password, None)?;
                    }
                    config::save(&config::path(), &draft_after)?;
                    service::set(manager, true)?;
                    Ok("Paired with the hub".into())
                }
            },
            Message::Done,
        )
    }

    fn pair(&mut self) -> Task<Message> {
        if self.busy {
            return Task::none();
        }
        if self.pair_user.trim().is_empty() {
            self.pair_ask = Some("Enter a username to pair.".into());
            return Task::none();
        }
        let host = self.draft.server.trim().to_string();
        let code = self.code.trim().to_string();
        let link = pair_link(&self.pair_link, &self.code)
            .or_else(|| host.starts_with("sinkd://").then(|| host.clone()));
        if link.is_none() && (host.is_empty() || code.is_empty()) {
            self.note("A pair code or a server link is required to pair", true);
            return Task::none();
        }
        let port = self.draft.pair_port.trim().to_string();
        let user = Some(self.pair_user.trim().to_string());
        let password = empty_none(&self.pair_password);
        if password.as_ref().is_none_or(|password| password.len() < 8) {
            self.note("Password must be at least 8 characters", true);
            return Task::none();
        }
        self.busy = true;
        Task::perform(
            async move {
                if let Some(link) = link {
                    daemon::pair_host(&link, None, None, user, password, None)
                } else {
                    let pair_port = if port.is_empty() {
                        None
                    } else {
                        Some(
                            port.parse::<u16>()
                                .map_err(|_| format!("port {port} is not a number"))?,
                        )
                    };
                    daemon::pair_host(&host, Some(code), pair_port, user, password, None)
                }
            },
            |result| Message::Done(result.map(|_| "Paired with the hub".into())),
        )
    }

    fn browse(&mut self, message: Message) -> Task<Message> {
        if self.loading {
            return Task::none();
        }
        self.peek = None;
        self.peek_for = None;
        let mut anchors = false;
        match message {
            Message::Pick(key, path) => {
                self.level = BrowseLevel::Anchor;
                self.crumb_menu = None;
                self.selected = Some(key);
                self.selected_path = path;
                self.dir.clear();
                self.head = None;
                self.entries.clear();
                self.row = None;
            }
            Message::Up => {
                let Some(up) = parent(&self.dir) else {
                    return Task::none();
                };
                self.row = Some(base_name(&self.dir).to_string());
                self.dir = up.to_string();
            }
            Message::Jump(dir) => {
                self.dir = dir;
                self.row = None;
            }
            Message::Enter(name) => {
                self.dir = child(&self.dir, &name);
                self.row = None;
            }
            Message::Refresh => anchors = true,
            _ => return Task::none(),
        }
        self.loading = true;
        let draft = self.saved.clone();
        let key = self.selected.clone();
        let dir = self.dir.clone();
        Task::perform(
            async move { fetch(draft, anchors, key, dir) },
            Message::Listed,
        )
    }

    fn preview_meta(&self) -> String {
        let Some(name) = &self.row else {
            return String::new();
        };
        let Some(entry) = self.entries.iter().find(|entry| &entry.name == name) else {
            return name.clone();
        };
        format!(
            "{}   {}   {}",
            name,
            listing::size_text(entry.size),
            listing::stamp(entry.mtime)
        )
    }

    fn load_preview(&mut self) -> Task<Message> {
        if self.level == BrowseLevel::Hub {
            return Task::none();
        }
        let Some(name) = self.row.clone() else {
            self.shown = preview::Shown::Off;
            return Task::none();
        };
        let Some(entry) = self
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .cloned()
        else {
            return Task::none();
        };
        self.preview_gen = self.preview_gen.wrapping_add(1);
        let gen = self.preview_gen;
        if entry.dir {
            self.shown = preview::Shown::Off;
            self.peek = None;
            self.peek_for = Some(name.clone());
            let draft = self.saved.clone();
            let key = self.selected.clone();
            let dir = child(&self.dir, &name);
            return Task::perform(
                async move {
                    fetch(draft, false, key, dir).and_then(|fetched| {
                        fetched
                            .dir
                            .map(|dir| dir.entries)
                            .ok_or_else(|| "missing listing".to_string())
                    })
                },
                move |result| Message::PeekListed(gen, result),
            );
        }
        self.peek = None;
        self.peek_for = None;
        let local = self.local(Some(&name)).map(std::path::PathBuf::from);
        if local.as_ref().is_some_and(|path| path.is_file()) {
            self.shown = preview::Shown::Loading;
            return Task::perform(
                async move { preview::load(&name, &entry, local.as_deref()) },
                move |result| Message::PreviewReady(gen, result),
            );
        }
        self.shown = preview::Shown::Note {
            title: name,
            detail: "Not on this machine".into(),
        };
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let page = match self.page {
            Page::Browse => browser::page(self),
            Page::Settings => settings::page(self),
            Page::Preview => preview::view(&self.shown, self.preview_meta(), true),
            Page::Setup => setup::page(self),
        };
        let body = container(page)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(style::main);
        let mut col = column![body];
        if matches!(self.page, Page::Browse | Page::Settings)
            && (self.draft != self.saved || !self.new_anchor.trim().is_empty())
        {
            col = col
                .push(rule::horizontal(1).style(style::divider))
                .push(settings::save_bar(self));
        }
        col = col
            .push(rule::horizontal(1).style(style::divider))
            .push(self.status_bar());
        if self.pair_ask.is_some() {
            iced::widget::Stack::with_children(vec![col.into(), pair_card(self)]).into()
        } else {
            col.into()
        }
    }

    fn status_bar(&self) -> Element<'_, Message> {
        let daemon = browser::daemon_control(self);
        let left: Element<'_, Message> = if let Some(error) = &self.list_error {
            row![
                dot(style::DANGER),
                text(error).size(12).color(style::TEXT),
                button(text("Retry").size(12))
                    .padding([2, 8])
                    .style(style::ghost)
                    .on_press(Message::Refresh),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
        } else {
            match &self.notice {
                Some(notice) => {
                    let tone = if notice.error {
                        style::DANGER
                    } else {
                        style::SUCCESS
                    };
                    row![
                        dot(tone),
                        text(&notice.text).size(12).color(style::TEXT),
                        button(icon(Icon::Close, 12.0, style::MUTED))
                            .padding(2)
                            .style(style::icon)
                            .on_press(Message::Dismiss),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .into()
                }
                None => {
                    let mut hint = match self.page {
                        Page::Browse if self.vim => {
                            "h/l parent/browse  ·  Enter opens  ·  j/k move  ·  Space marks  ·  Esc clears marks"
                        }
                        Page::Browse => {
                            "Double-click a folder to open it  ·  Backspace goes up  ·  F5 refreshes"
                        }
                        Page::Settings => "Ctrl+S saves  ·  Esc goes back",
                        Page::Preview => "Esc goes back",
                        Page::Setup if self.setup_hub.is_none() => "Choose hub or client",
                        Page::Setup => "Choose a folder, then continue",
                    };
                    if self.page == Page::Browse && !self.marks.is_empty() {
                        hint = "Esc clears marks";
                    }
                    text(hint).size(12).color(style::FAINT).into()
                }
            }
        };
        let marks = if self.page == Page::Browse && !self.marks.is_empty() {
            Some(
                text(format!("{} marked", self.marks.len()))
                    .size(12)
                    .color(style::WARNING),
            )
        } else {
            None
        };
        let right = match self.page {
            Page::Browse if self.level == BrowseLevel::Anchor && self.head.is_some() => {
                let dirs = self.entries.iter().filter(|entry| entry.dir).count();
                let files = self.entries.len() - dirs;
                format!(
                    "{dirs} {}, {files} {}",
                    plural(dirs, "folder"),
                    plural(files, "file")
                )
            }
            Page::Settings => config::path().display().to_string(),
            _ => String::new(),
        };
        let mut line = row![daemon, left].spacing(12).align_y(Alignment::Center);
        if let Some(marks) = marks {
            line = line.push(marks);
        }
        line = line.push(Space::new().width(Length::Fill));
        if !right.is_empty() {
            line = line.push(text(right).size(12).color(style::FAINT));
        }
        line = line.push(
            text(concat!("sinkd-ui ", env!("CARGO_PKG_VERSION")))
                .size(12)
                .color(style::FAINT),
        );
        container(line)
            .height(28)
            .padding([0, 12])
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .style(style::bar)
            .into()
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

/// A small colored circle, for status.
fn dot<'a>(tone: iced::Color) -> Element<'a, Message> {
    container(Space::new().width(8).height(8))
        .style(style::dot(tone))
        .into()
}

fn open_hub() -> Task<Message> {
    Task::perform(
        async { daemon::open_hub_page().map(|()| String::new()) },
        Message::Done,
    )
}

fn open(path: String) -> Task<Message> {
    Task::perform(
        async move { daemon::open_path(&path).map(|()| String::new()) },
        Message::Done,
    )
}

fn fetch(draft: Draft, anchors: bool, key: Option<String>, dir: String) -> Result<Fetched, String> {
    let anchors = anchors.then(|| folder_roots(&draft));
    let dir = match key {
        None => None,
        Some(key) if Path::new(&key).is_absolute() => {
            let extra = client_ignore(&draft, &key);
            Some(client_dir(Path::new(&key), &dir, &extra)?)
        }
        Some(key) => Some(hub_dir(&key, &dir)?),
    };
    Ok(Fetched { anchors, dir })
}

fn folder_roots(draft: &Draft) -> Vec<HubAnchor> {
    let mut roots = client_roots(draft);
    let state = sinkd_core::state_dir("sinkd");
    let Ok(remote) = runtime::block_on(sinkd_client::anchors(None, &state, None)) else {
        return roots;
    };
    for anchor in remote {
        let local = draft
            .anchors
            .iter()
            .any(|saved| sinkd_core::hub_name(&saved.path) == sinkd_core::hub_name(&anchor.path));
        if local {
            continue;
        }
        let expanded = sinkd_core::expand(&anchor.path);
        let path = expanded.to_string_lossy().into_owned();
        let key = if expanded.is_dir() {
            path.clone()
        } else {
            anchor.key
        };
        roots.push(HubAnchor {
            key,
            path,
            user: anchor.user,
            share: false,
            head: anchor.head,
        });
    }
    roots
}

fn hub_dir(anchor_key: &str, dir: &str) -> Result<HubDir, String> {
    let state = sinkd_core::state_dir("sinkd");
    let listing = runtime::block_on(sinkd_client::list(None, &state, None, anchor_key, dir))?;
    Ok(HubDir {
        head: listing.head,
        entries: listing
            .entries
            .into_iter()
            .map(|entry| HubEntry {
                dir: entry.dir,
                name: entry.name,
                size: entry.size,
                mtime: entry.mtime,
            })
            .collect(),
    })
}

fn notify_conflicts(added: usize) {
    let body = format!("{added} saved in ~/sinkd/_conflicts_/");
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("osascript")
        .args([
            "-e",
            &format!("display notification \"{body}\" with title \"sinkd\""),
        ])
        .status();
    #[cfg(not(target_os = "macos"))]
    let _ = std::process::Command::new("notify-send")
        .args(["sinkd", &body])
        .status();
}

fn empty_none(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

fn login_name() -> String {
    std::env::var("USER")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_default()
}

fn pair_link(link: &str, code: &str) -> Option<String> {
    let link = link.trim();
    if link.starts_with("sinkd://") {
        return Some(link.to_string());
    }
    let code = code.trim();
    code.starts_with("sinkd://").then(|| code.to_string())
}

fn pair_card(app: &App) -> Element<'_, Message> {
    let Some(ask) = &app.pair_ask else {
        return Space::new().into();
    };
    let card = container(
        column![
            text(ask).size(15).font(style::BOLD),
            button(text("OK").size(13))
                .padding([6, 14])
                .style(style::primary)
                .on_press(Message::DismissPairAsk),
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

fn same_folder(left: &str, right: &str) -> bool {
    sinkd_core::expand(left) == sinkd_core::expand(right)
}

fn stopped_folders(saved: &Draft, draft: &Draft) -> Vec<String> {
    let mut kept = BTreeSet::new();
    for anchor in &draft.anchors {
        kept.insert(sinkd_core::expand(&anchor.path));
    }
    let mut stopped = Vec::new();
    for anchor in &saved.anchors {
        let path = sinkd_core::expand(&anchor.path);
        if !kept.contains(&path) {
            stopped.push(anchor.path.clone());
        }
    }
    stopped
}

fn drop_stopped(stopped: &[String], delete: bool) -> Result<(), String> {
    let state = sinkd_core::state_dir("sinkd");
    runtime::block_on(async {
        let client = sinkd_client::HubClient::open(None, &state, None).await?;
        for path in stopped {
            client.drop_anchor(path.clone(), delete).await?;
        }
        client.close().await
    })
}

fn drop_hidden(
    gone: &BTreeSet<(String, String)>,
    entries: &mut Vec<HubEntry>,
    key: &str,
    dir: &str,
) {
    entries.retain(|entry| !gone.contains(&(key.to_string(), preview::rel(dir, &entry.name))));
}

fn trash_paths(victims: &[Victim]) -> Result<(), String> {
    for victim in victims {
        trash::delete(&victim.path).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn purge_paths(victims: &[Victim]) -> Result<(), String> {
    for victim in victims {
        let meta = std::fs::symlink_metadata(&victim.path).map_err(|error| error.to_string())?;
        if meta.file_type().is_symlink() || meta.is_file() {
            std::fs::remove_file(&victim.path).map_err(|error| error.to_string())?;
        } else {
            std::fs::remove_dir_all(&victim.path).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{same_folder, stopped_folders};
    use crate::config::{AnchorDraft, Draft};

    #[test]
    fn tilde_and_home_are_the_same_folder() {
        let home = sinkd_core::expand("~");
        let docs = home.join("Documents");
        assert!(same_folder("~/Documents", &docs.to_string_lossy()));
        assert!(!same_folder("~/Documents", "~/Downloads"));
    }

    #[test]
    fn stopped_folders_are_the_saved_paths_missing_from_the_draft() {
        let saved = Draft {
            anchors: vec![AnchorDraft {
                path: "/Users/tony/Desktop".into(),
                ignore: String::new(),
            }],
            ..Draft::default()
        };
        let draft = Draft {
            anchors: vec![AnchorDraft {
                path: "/Users/tony/Downloads".into(),
                ignore: String::new(),
            }],
            ..Draft::default()
        };
        assert_eq!(
            stopped_folders(&saved, &draft),
            ["/Users/tony/Desktop".to_string()]
        );
    }
}
