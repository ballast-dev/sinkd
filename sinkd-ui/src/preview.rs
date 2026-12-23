//! The file preview panel. Local files are read directly. Hub-only files are fetched into the cache.

use std::path::{Path, PathBuf};

use iced::widget::{
    center, column, container, image, markdown, row, scrollable, svg, text, text_editor, Space,
};
use iced::{Alignment, Element, Length};

use crate::highlight::{self, Highlighter};
use crate::icon::{icon, Icon};
use crate::listing::{child, size_text, stamp, HubEntry};
use crate::{style, Message};

const TEXT_CAP: u64 = 2 * 1024 * 1024;
const IMAGE_CAP: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum Loaded {
    Image(image::Handle),
    Svg(svg::Handle),
    Code { text: String, syntax: String },
    Markdown(String),
    Plain(String),
    Note { title: String, detail: String },
}

pub enum Shown {
    Off,
    Loading,
    Image(image::Handle),
    Svg(svg::Handle),
    Code {
        content: text_editor::Content,
        syntax: String,
    },
    Markdown {
        raw: String,
        items: Vec<markdown::Item>,
        source: bool,
    },
    Plain(text_editor::Content),
    Note {
        title: String,
        detail: String,
    },
}

impl Shown {
    pub fn from_loaded(loaded: Loaded) -> Self {
        match loaded {
            Loaded::Image(handle) => Shown::Image(handle),
            Loaded::Svg(handle) => Shown::Svg(handle),
            Loaded::Code { text, syntax } => Shown::Code {
                content: text_editor::Content::with_text(&text),
                syntax,
            },
            Loaded::Markdown(text) => Shown::Markdown {
                items: markdown::parse(&text).collect(),
                raw: text,
                source: false,
            },
            Loaded::Plain(text) => Shown::Plain(text_editor::Content::with_text(&text)),
            Loaded::Note { title, detail } => Shown::Note { title, detail },
        }
    }
}

pub fn cache_file(anchor: &str, head: u64, rel: &str) -> PathBuf {
    let mut path = cache_root().join(safe(anchor)).join(head.to_string());
    for part in rel.split('/').filter(|part| !part.is_empty()) {
        path.push(safe(part));
    }
    path
}

/// Drop cached copies of this anchor from before `head`.
pub fn drop_old(anchor: &str, head: u64) {
    let dir = cache_root().join(safe(anchor));
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let keep = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok())
            == Some(head);
        if !keep {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn cache_root() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".cache"));
    base.join("sinkd")
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
}

fn safe(part: &str) -> String {
    part.replace('/', "_")
}

/// What to show for one entry. `local` is the file on this machine, when it exists.
pub fn load(name: &str, entry: &HubEntry, local: Option<&Path>) -> Result<Loaded, String> {
    if entry.dir {
        return Ok(Loaded::Note {
            title: name.into(),
            detail: "Folder".into(),
        });
    }
    let kind = kind_of(name);
    if matches!(kind, Kind::Image | Kind::Svg) && entry.size > IMAGE_CAP
        || matches!(kind, Kind::Text | Kind::Markdown | Kind::Code) && entry.size > TEXT_CAP
    {
        return Ok(Loaded::Note {
            title: "Too large to preview".into(),
            detail: size_text(entry.size),
        });
    }
    let path = match local {
        Some(path) => path.to_path_buf(),
        None => return Err("not local".into()),
    };
    match kind {
        Kind::Image => Ok(Loaded::Image(image::Handle::from_path(path))),
        Kind::Svg => Ok(Loaded::Svg(svg::Handle::from_path(path))),
        Kind::Markdown => Ok(Loaded::Markdown(read_text(&path)?)),
        Kind::Code | Kind::Text | Kind::Other => {
            let text = read_text(&path)?;
            let first = text.lines().next().unwrap_or("");
            match highlight::syntax_name(name, first) {
                Some(syntax) => Ok(Loaded::Code {
                    text,
                    syntax: syntax.to_string(),
                }),
                None if text_ok(&text) => Ok(Loaded::Plain(text)),
                None => Ok(Loaded::Note {
                    title: label(name).into(),
                    detail: format!("{}   {}", size_text(entry.size), stamp(entry.mtime)),
                }),
            }
        }
    }
}

enum Kind {
    Image,
    Svg,
    Markdown,
    Code,
    Text,
    Other,
}

fn kind_of(name: &str) -> Kind {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff" => Kind::Image,
        "svg" => Kind::Svg,
        "md" | "markdown" => Kind::Markdown,
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "h" | "cpp" | "java" | "toml"
        | "json" | "yaml" | "yml" | "html" | "css" | "sh" | "rb" | "php" | "swift" | "kt"
        | "sql" | "zig" | "nix" => Kind::Code,
        "txt" | "log" | "conf" | "cfg" => Kind::Text,
        _ => Kind::Other,
    }
}

fn label(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "PDF",
        "mp3" | "flac" | "wav" | "ogg" => "Audio",
        "mp4" | "mkv" | "webm" | "mov" => "Video",
        "zip" | "tar" | "gz" | "7z" | "xz" => "Archive",
        "doc" | "docx" | "odt" | "xls" | "xlsx" | "ods" | "ppt" | "pptx" => "Document",
        _ => "File",
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.contains(&0) {
        return Err("binary".into());
    }
    String::from_utf8(bytes).map_err(|_| "binary".into())
}

fn text_ok(text: &str) -> bool {
    !text.contains('\0')
}

pub fn rel(dir: &str, name: &str) -> String {
    child(dir, name)
}

/// Right-pane preview: folder listings are handled in the browser; this is for files only.
pub fn pane_view<'a>(shown: &'a Shown) -> Element<'a, Message> {
    let unable = || pane_note();
    let body: Element<'a, Message> = match shown {
        Shown::Off | Shown::Note { .. } => unable(),
        Shown::Loading => center(text("Loading...").size(13).color(style::MUTED)).into(),
        Shown::Image(handle) => {
            center(container(image(handle).content_fit(iced::ContentFit::Contain)).padding(8))
                .into()
        }
        Shown::Svg(handle) => center(
            container(svg(handle.clone()).width(Length::Fill).height(Length::Fill)).padding(8),
        )
        .into(),
        Shown::Code { content, syntax } => scroll_body(
            text_editor(content)
                .font(iced::Font::MONOSPACE)
                .size(13)
                .padding(8)
                .wrapping(text::Wrapping::None)
                .highlight_with::<Highlighter>(syntax.clone(), code_format)
                .style(style::code),
        ),
        Shown::Markdown { raw, items, source } => {
            let body: Element<'a, Message> = if *source {
                scroll_body(container(text(raw).font(iced::Font::MONOSPACE).size(13)).padding(8))
            } else {
                scroll_body(
                    container(markdown::view(items, iced::Theme::Dark).map(|_| Message::Dismiss))
                        .padding(8),
                )
            };
            column![markdown_toggle(*source), body].spacing(8).into()
        }
        Shown::Plain(content) => scroll_body(
            text_editor(content)
                .font(iced::Font::MONOSPACE)
                .size(13)
                .padding(8)
                .wrapping(text::Wrapping::None)
                .style(style::code),
        ),
    };
    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn pane_note<'a>() -> Element<'a, Message> {
    center(text("Unable to show preview").size(13).color(style::FAINT)).into()
}

fn scroll_body<'a>(body: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    crate::pane::scroll(body)
}

pub fn view<'a>(shown: &'a Shown, meta: String, wide: bool) -> Element<'a, Message> {
    let body: Element<'a, Message> = match shown {
        Shown::Off => return Space::new().into(),
        Shown::Loading => center(text("Loading preview...").color(style::MUTED)).into(),
        Shown::Image(handle) => center(image(handle).content_fit(iced::ContentFit::Contain)).into(),
        Shown::Svg(handle) => {
            center(svg(handle.clone()).width(Length::Fill).height(Length::Fill)).into()
        }
        Shown::Code { content, syntax } => crate::pane::scroll(
            text_editor(content)
                .font(iced::Font::MONOSPACE)
                .size(13)
                .padding(8)
                .wrapping(text::Wrapping::None)
                .highlight_with::<Highlighter>(syntax.clone(), code_format)
                .style(style::code),
        ),
        Shown::Markdown { raw, items, source } => {
            let body: Element<'a, Message> = if *source {
                text(raw).font(iced::Font::MONOSPACE).into()
            } else {
                scrollable(markdown::view(items, iced::Theme::Dark).map(|_| Message::Dismiss))
                    .into()
            };
            column![markdown_toggle(*source), body].spacing(8).into()
        }
        Shown::Plain(content) => crate::pane::scroll(
            text_editor(content)
                .font(iced::Font::MONOSPACE)
                .size(13)
                .padding(8)
                .wrapping(text::Wrapping::None)
                .style(style::code),
        ),
        Shown::Note { title, detail } => center(
            column![
                icon(Icon::File, 40.0, style::FAINT),
                text(title).size(16).font(style::BOLD),
                text(detail).size(13).color(style::MUTED),
            ]
            .spacing(8)
            .align_x(Alignment::Center),
        )
        .into(),
    };
    let width = if wide {
        Length::Fill
    } else {
        Length::Fixed(380.0)
    };
    container(column![text(meta).size(12).color(style::MUTED), body].spacing(8))
        .padding(12)
        .width(width)
        .height(Length::Fill)
        .into()
}

pub fn markdown_toggle(source: bool) -> Element<'static, Message> {
    row![
        button_label("Rendered", !source, Message::MarkdownSource(false)),
        button_label("Source", source, Message::MarkdownSource(true)),
    ]
    .spacing(6)
    .into()
}

fn code_format(
    color: &iced::Color,
    _theme: &iced::Theme,
) -> iced::advanced::text::highlighter::Format<iced::Font> {
    iced::advanced::text::highlighter::Format {
        color: Some(*color),
        font: Some(iced::Font::MONOSPACE),
    }
}

fn button_label(label: &'static str, on: bool, message: Message) -> Element<'static, Message> {
    iced::widget::button(text(label).size(12))
        .padding([4, 8])
        .style(style::link(on))
        .on_press(message)
        .into()
}
