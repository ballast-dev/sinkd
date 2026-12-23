//! Settings form over the shared `client.toml` draft. UI-only prefs stay in `ui.toml`.
//!
//! shortcut: ignore patterns are comma-separated in the form, so a pattern that contains a comma will split.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sinkd_core::{
    client_config_path, load_client_draft, save_client_draft, AnchorDraft as CoreAnchor, ClientDraft,
};

#[derive(Debug, Default, Deserialize, Serialize)]
struct Ui {
    vim: Option<bool>,
    hub: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Draft {
    pub server: String,
    pub zenoh_port: String,
    pub pair_port: String,
    pub anchors: Vec<AnchorDraft>,
    pub shares: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorDraft {
    pub path: String,
    pub ignore: String,
}

pub fn ui_path() -> PathBuf {
    path()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("sinkd-ui")
        .join("ui.toml")
}

/// Vim-style keyboard navigation in the file browser.
pub fn load_vim() -> bool {
    read_ui().vim.unwrap_or(false)
}

pub fn save_vim(on: bool) {
    let mut ui = read_ui();
    ui.vim = Some(on);
    write_ui(&ui);
}

/// Hub browse. First launch stays on the client folders.
pub fn load_hub() -> bool {
    read_ui().hub.unwrap_or(false)
}

pub fn save_hub(on: bool) {
    let mut ui = read_ui();
    ui.hub = Some(on);
    write_ui(&ui);
}

pub fn ignore_list(text: &str) -> Vec<String> {
    split_ignore(text)
}

fn read_ui() -> Ui {
    let Ok(text) = fs::read_to_string(ui_path()) else {
        return Ui::default();
    };
    toml::from_str(&text).unwrap_or_default()
}

fn write_ui(ui: &Ui) {
    let path = ui_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = toml::to_string_pretty(ui) {
        let _ = fs::write(path, text);
    }
}

pub fn path() -> PathBuf {
    client_config_path()
}

/// First launch: nothing saved yet, so the window asks hub-or-client, a folder, and a pair code.
pub fn needs_setup(draft: &Draft) -> bool {
    draft.server.trim().is_empty() && draft.anchors.is_empty()
}

pub fn load(path: &Path) -> Result<Draft, String> {
    Ok(from_core(load_client_draft(path)?))
}

pub fn save(path: &Path, draft: &Draft) -> Result<(), String> {
    save_client_draft(path, &to_core(draft)?)
}

fn from_core(draft: ClientDraft) -> Draft {
    Draft {
        server: draft.server,
        zenoh_port: draft.zenoh_port.map(|p| p.to_string()).unwrap_or_default(),
        pair_port: draft.pair_port.map(|p| p.to_string()).unwrap_or_default(),
        anchors: draft
            .anchors
            .into_iter()
            .map(|anchor| AnchorDraft {
                path: anchor.path,
                ignore: anchor.ignore.join(", "),
            })
            .collect(),
        shares: draft.shares,
    }
}

fn to_core(draft: &Draft) -> Result<ClientDraft, String> {
    Ok(ClientDraft {
        server: draft.server.clone(),
        zenoh_port: port(&draft.zenoh_port)?,
        pair_port: port(&draft.pair_port)?,
        anchors: draft
            .anchors
            .iter()
            .map(|anchor| CoreAnchor {
                path: anchor.path.clone(),
                ignore: split_ignore(&anchor.ignore),
            })
            .collect(),
        shares: draft.shares.clone(),
    })
}

fn split_ignore(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

fn port(text: &str) -> Result<Option<u16>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<u16>()
        .map(Some)
        .map_err(|_| format!("port {text} is not a number"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinkd_core::{parse_client_draft, render_client_draft};

    #[test]
    fn string_anchors_and_tables_round_trip() {
        let draft = from_core(
            parse_client_draft(
                "server = \"hub\"\nzenoh_port = 7447\nanchors = [\"/data\"]\nshares = [\"/shared\"]\n",
            )
            .unwrap(),
        );
        assert_eq!(draft.server, "hub");
        assert_eq!(draft.anchors[0].path, "/data");
        assert_eq!(draft.shares, ["/shared"]);
        let again = from_core(
            parse_client_draft(&render_client_draft(&to_core(&draft).unwrap()).unwrap()).unwrap(),
        );
        assert_eq!(again.anchors[0].path, "/data");
        let table = from_core(
            parse_client_draft("[[anchors]]\npath = \"/notes\"\nexcludes = [\"old/\"]\n").unwrap(),
        );
        assert_eq!(table.anchors[0].ignore, "old/");
    }

    #[test]
    fn empty_draft_needs_setup() {
        assert!(needs_setup(&Draft::default()));
        let draft = Draft {
            server: "hub".into(),
            ..Draft::default()
        };
        assert!(!needs_setup(&draft));
    }
}
