//! Syntax name lookup and an iced highlighter over the two-face syntax set.

use std::sync::OnceLock;

use iced::Color;
use syntect::easy::HighlightLines;
use syntect::highlighting::Theme;
use syntect::parsing::{SyntaxReference, SyntaxSet};

pub fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(two_face::syntax::extra_newlines)
}

fn theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        two_face::theme::extra()
            .get(two_face::theme::EmbeddedThemeName::OneHalfDark)
            .clone()
    })
}

/// Sublime syntax name for a file, from its name and then its first line.
pub fn syntax_name(file_name: &str, first_line: &str) -> Option<&'static str> {
    let set = syntaxes();
    let by_name = PathExt::file_name(file_name);
    if let Some(syntax) = set.find_syntax_by_name(by_name) {
        return Some(syntax.name.as_str());
    }
    if let Some(ext) = std::path::Path::new(file_name)
        .extension()
        .and_then(|ext| ext.to_str())
    {
        if let Some(syntax) = set.find_syntax_by_extension(ext) {
            return Some(syntax.name.as_str());
        }
    }
    set.find_syntax_by_first_line(first_line)
        .map(|syntax| syntax.name.as_str())
}

/// `Dockerfile`, `Makefile`, and friends are names, not extensions.
struct PathExt;
impl PathExt {
    fn file_name(path: &str) -> &str {
        std::path::Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(path)
    }
}

pub struct Highlighter {
    lines: HighlightLines<'static>,
    at: usize,
    name: String,
}

impl iced::advanced::text::Highlighter for Highlighter {
    type Settings = String;
    type Highlight = Color;
    type Iterator<'a> = std::vec::IntoIter<(std::ops::Range<usize>, Color)>;

    fn new(settings: &Self::Settings) -> Self {
        let syntax = syntaxes()
            .find_syntax_by_name(settings)
            .unwrap_or_else(|| syntaxes().find_syntax_plain_text());
        Self::from_syntax(syntax)
    }

    fn update(&mut self, new_settings: &Self::Settings) {
        if self.name != *new_settings {
            *self = Self::new(new_settings);
        }
    }

    fn change_line(&mut self, line: usize) {
        if line < self.at {
            let name = self.name.clone();
            *self = Self::new(&name);
        }
        self.at = line;
    }

    fn highlight_line(&mut self, line: &str) -> Self::Iterator<'_> {
        self.at += 1;
        let ranges = self
            .lines
            .highlight_line(line, syntaxes())
            .unwrap_or_default();
        let mut out = Vec::new();
        let mut start = 0;
        for (style, text) in ranges {
            let end = start + text.len();
            out.push((
                start..end,
                Color::from_rgba8(
                    style.foreground.r,
                    style.foreground.g,
                    style.foreground.b,
                    1.0,
                ),
            ));
            start = end;
        }
        out.into_iter()
    }

    fn current_line(&self) -> usize {
        self.at
    }
}

impl Highlighter {
    fn from_syntax(syntax: &SyntaxReference) -> Self {
        Self {
            name: syntax.name.clone(),
            lines: HighlightLines::new(syntax, theme()),
            at: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::syntax_name;

    #[test]
    fn extensions_names_and_a_shebang() {
        assert_eq!(syntax_name("main.rs", ""), Some("Rust"));
        assert_eq!(syntax_name("page.tsx", ""), Some("TypeScriptReact"));
        assert_eq!(syntax_name("Dockerfile", ""), Some("Dockerfile"));
        assert_eq!(
            syntax_name("run", "#!/usr/bin/env python3\n"),
            Some("Python")
        );
    }
}
