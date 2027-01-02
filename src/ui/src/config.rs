//! Settings form over the shared `client.toml` draft. UI-only prefs stay in `ui.toml`.
//!
//! shortcut: ignore patterns are comma-separated in the form, so a pattern that contains a comma will split.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sinkd_core::{
    client_config_path, load_client_draft, save_client_draft, AnchorDraft as CoreAnchor,
    ClientDraft,
};

#[derive(Debug, Default, Deserialize, Serialize)]
struct Ui {
    vim: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Draft {
    pub server: String,
    pub zenoh_port: String,
    pub pair_port: String,
    pub anchors: Vec<AnchorDraft>,
    pub encryption: bool,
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
pub fn load_vim() -> Result<bool, String> {
    Ok(read_ui()?.vim.unwrap_or(false))
}

/// Leaves a file it cannot read as it is.
pub fn save_vim(on: bool) -> Result<(), String> {
    let mut ui = read_ui()?;
    ui.vim = Some(on);
    write_ui(&ui)
}

pub fn ignore_list(text: &str) -> Vec<String> {
    split_ignore(text)
}

fn read_ui() -> Result<Ui, String> {
    let path = ui_path();
    let failed = |e: String| format!("{}: {e}", path.display());
    match sinkd_core::read_owned_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| failed(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ui::default()),
        Err(e) => Err(failed(e.to_string())),
    }
}

fn write_ui(ui: &Ui) -> Result<(), String> {
    let path = ui_path();
    let failed = |e: String| format!("{}: {e}", path.display());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| failed(e.to_string()))?;
    }
    let text = toml::to_string_pretty(ui).map_err(|e| failed(e.to_string()))?;
    fs::write(&path, text).map_err(|e| failed(e.to_string()))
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
        encryption: draft.encryption,
        anchors: draft
            .anchors
            .into_iter()
            .map(|anchor| AnchorDraft {
                path: anchor.path,
                ignore: anchor.ignore.join(", "),
            })
            .collect(),
    }
}

fn to_core(draft: &Draft) -> Result<ClientDraft, String> {
    Ok(ClientDraft {
        server: draft.server.clone(),
        zenoh_port: port(&draft.zenoh_port)?,
        pair_port: port(&draft.pair_port)?,
        encryption: draft.encryption,
        anchors: draft
            .anchors
            .iter()
            .map(|anchor| CoreAnchor {
                path: anchor.path.clone(),
                ignore: split_ignore(&anchor.ignore),
            })
            .collect(),
    })
}

/// Lines describing what Save will change.
pub fn changes(saved: &Draft, draft: &Draft) -> Vec<String> {
    let mut lines = Vec::new();
    if saved.server != draft.server {
        lines.push(format!("Hub address: {}", draft.server));
    }
    if saved.zenoh_port != draft.zenoh_port {
        lines.push("Sync port".into());
    }
    if saved.pair_port != draft.pair_port {
        lines.push("Pair port".into());
    }
    for anchor in &draft.anchors {
        match saved.anchors.iter().find(|old| old.path == anchor.path) {
            None => lines.push(format!("Add {}", anchor.path)),
            Some(old) if old.ignore != anchor.ignore => {
                lines.push(format!("Change ignore patterns for {}", anchor.path));
            }
            Some(_) => {}
        }
    }
    for anchor in &saved.anchors {
        if !draft.anchors.iter().any(|new| new.path == anchor.path) {
            lines.push(format!("Stop syncing {}", anchor.path));
        }
    }
    lines
}

/// Keep the user's edits on top of a config file that changed outside this window.
pub fn rebase(disk: &Draft, saved: &Draft, draft: &Draft) -> Draft {
    let mut next = disk.clone();
    if draft.server != saved.server {
        next.server = draft.server.clone();
    }
    if draft.zenoh_port != saved.zenoh_port {
        next.zenoh_port = draft.zenoh_port.clone();
    }
    if draft.pair_port != saved.pair_port {
        next.pair_port = draft.pair_port.clone();
    }
    for anchor in &saved.anchors {
        if !draft.anchors.iter().any(|item| item.path == anchor.path) {
            next.anchors.retain(|item| item.path != anchor.path);
        }
    }
    for anchor in &draft.anchors {
        if let Some(slot) = next
            .anchors
            .iter_mut()
            .find(|item| item.path == anchor.path)
        {
            if saved
                .anchors
                .iter()
                .find(|item| item.path == anchor.path)
                .is_none_or(|old| old.ignore != anchor.ignore)
            {
                slot.ignore = anchor.ignore.clone();
            }
        } else if !saved.anchors.iter().any(|item| item.path == anchor.path) {
            next.anchors.push(anchor.clone());
        }
    }
    next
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
    fn a_broken_ui_file_is_reported_and_kept() {
        let home = std::env::temp_dir().join(format!("sinkd-ui-prefs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        std::env::set_var("XDG_CONFIG_HOME", &home);
        fs::create_dir_all(ui_path().parent().unwrap()).unwrap();
        fs::write(ui_path(), "vim = maybe\n").unwrap();
        assert!(load_vim().is_err());
        assert!(save_vim(true).is_err());
        assert_eq!(fs::read_to_string(ui_path()).unwrap(), "vim = maybe\n");
        let _ = fs::remove_dir_all(&home);
    }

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
    fn change_list_names_added_and_stopped_anchors() {
        let saved = Draft {
            anchors: vec![AnchorDraft {
                path: "~/Music".into(),
                ignore: String::new(),
            }],
            ..Draft::default()
        };
        let draft = Draft {
            anchors: vec![AnchorDraft {
                path: "~/Photos".into(),
                ignore: String::new(),
            }],
            ..Draft::default()
        };
        assert_eq!(
            changes(&saved, &draft),
            ["Add ~/Photos", "Stop syncing ~/Music"]
        );
    }

    #[test]
    fn outside_anchor_survives_a_local_edit() {
        let saved = Draft {
            server: "hub".into(),
            anchors: vec![AnchorDraft {
                path: "~/Documents".into(),
                ignore: String::new(),
            }],
            ..Draft::default()
        };
        let disk = Draft {
            server: "hub".into(),
            anchors: vec![
                AnchorDraft {
                    path: "~/Documents".into(),
                    ignore: String::new(),
                },
                AnchorDraft {
                    path: "~/Added".into(),
                    ignore: String::new(),
                },
            ],
            ..Draft::default()
        };
        let draft = Draft {
            server: "other".into(),
            anchors: saved.anchors.clone(),
            ..Draft::default()
        };
        let merged = rebase(&disk, &saved, &draft);
        assert_eq!(merged.server, "other");
        assert!(merged.anchors.iter().any(|anchor| anchor.path == "~/Added"));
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
