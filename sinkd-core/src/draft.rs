//! `client.toml` as a form can load and save it. Empty server or anchors are allowed.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::paths::config_dir;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClientDraft {
    pub server: String,
    pub zenoh_port: Option<u16>,
    pub pair_port: Option<u16>,
    pub anchors: Vec<AnchorDraft>,
    pub shares: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AnchorDraft {
    pub path: String,
    pub ignore: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct File {
    #[serde(skip_serializing_if = "Option::is_none")]
    server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    zenoh_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pair_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    anchors: Option<Vec<AnchorSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shares: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum AnchorSpec {
    Path(String),
    Table {
        path: String,
        #[serde(default, alias = "excludes")]
        ignore: Vec<String>,
    },
}

#[must_use]
pub fn client_config_path() -> PathBuf {
    config_dir().join("client.toml")
}

pub fn load_client_draft(path: &Path) -> Result<ClientDraft, String> {
    if !path.exists() {
        return Ok(ClientDraft::default());
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_client_draft(&text).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn parse_client_draft(text: &str) -> Result<ClientDraft, String> {
    let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut anchors = Vec::new();
    for spec in file.anchors.unwrap_or_default() {
        let (path, ignore) = match spec {
            AnchorSpec::Path(path) => (path, Vec::new()),
            AnchorSpec::Table { path, ignore } => (path, ignore),
        };
        anchors.push(AnchorDraft { path, ignore });
    }
    Ok(ClientDraft {
        server: file.server.unwrap_or_default(),
        zenoh_port: file.zenoh_port,
        pair_port: file.pair_port,
        anchors,
        shares: file.shares.unwrap_or_default(),
    })
}

pub fn save_client_draft(path: &Path, draft: &ClientDraft) -> Result<(), String> {
    let text = render_client_draft(draft)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    crate::atomic_write(path, text.as_bytes())
}

pub fn render_client_draft(draft: &ClientDraft) -> Result<String, String> {
    let anchors: Vec<AnchorSpec> = draft
        .anchors
        .iter()
        .filter(|anchor| !anchor.path.trim().is_empty())
        .map(|anchor| AnchorSpec::Table {
            path: anchor.path.trim().to_string(),
            ignore: anchor
                .ignore
                .iter()
                .map(|item| item.trim().to_string())
                .filter(|item| !item.is_empty())
                .collect(),
        })
        .collect();
    let shares: Vec<String> = draft
        .shares
        .iter()
        .map(|share| share.trim().to_string())
        .filter(|share| !share.is_empty())
        .collect();
    let file = File {
        server: empty_none(&draft.server),
        zenoh_port: draft.zenoh_port,
        pair_port: draft.pair_port,
        anchors: if anchors.is_empty() {
            None
        } else {
            Some(anchors)
        },
        shares: if shares.is_empty() {
            None
        } else {
            Some(shares)
        },
    };
    toml::to_string_pretty(&file).map_err(|e| e.to_string())
}

fn empty_none(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_anchors_and_tables_round_trip() {
        let draft = parse_client_draft(
            "server = \"hub\"\nzenoh_port = 7447\nanchors = [\"/data\"]\nshares = [\"/shared\"]\n",
        )
        .unwrap();
        assert_eq!(draft.server, "hub");
        assert_eq!(draft.anchors[0].path, "/data");
        assert_eq!(draft.shares, ["/shared"]);
        let again = parse_client_draft(&render_client_draft(&draft).unwrap()).unwrap();
        assert_eq!(again.anchors[0].path, "/data");
        let table = parse_client_draft("[[anchors]]\npath = \"/notes\"\nexcludes = [\"old/\"]\n").unwrap();
        assert_eq!(table.anchors[0].ignore, ["old/"]);
    }
}
