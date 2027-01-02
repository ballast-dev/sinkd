//! Control messages carried on Zenoh. File bytes never go through here.

use serde::{Deserialize, Serialize};

pub const VERSION: u8 = 1;

/// Largest control request the hub reads.
pub const MAX_REQUEST: usize = 128 * 1024 * 1024;

/// Most changes, paths, or folders one request may name.
pub const MAX_ENTRIES: usize = 500_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub version: u8,
    pub client_id: String,
    pub secret: [u8; 32],
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Body {
    Tree {
        name: String,
        known_head: u64,
    },
    Pull {
        name: String,
        paths: Vec<String>,
        #[serde(default)]
        encryption: bool,
    },
    Push {
        name: String,
        changes: Vec<Change>,
        #[serde(default)]
        encryption: bool,
    },
    Commit {
        token: [u8; 16],
        paths: Vec<String>,
    },
    Anchors,
    List {
        anchor_key: String,
        dir: String,
    },
    /// Send one file or directory of an existing anchor. `path` is relative to the anchor root.
    Get {
        anchor_key: String,
        path: String,
        #[serde(default)]
        encryption: bool,
    },
    /// Full set of folders this device syncs. Replaces the previous set.
    Watch {
        host: String,
        anchors: Vec<WatchAnchor>,
    },
    /// This device stopped watching one folder. `delete` asks to remove the hub copy.
    Drop {
        name: String,
        delete: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub base: Option<[u8; 32]>,
    pub new: Option<WireEntry>,
    pub age_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireEntry {
    pub kind: u8,
    pub hash: [u8; 32],
    pub size: u64,
    pub exec: bool,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchAnchor {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    Granted {
        data_port: u16,
        token: [u8; 16],
        head: u64,
        client_sends: bool,
        delete: bool,
        update_only: bool,
        /// Set for `Get` when `path` is a directory. Sync leaves it false.
        dir: bool,
        /// Per-transfer AEGIS key. `None` leaves file bytes in the clear.
        key: Option<[u8; 16]>,
    },
    Need {
        data_port: u16,
        token: [u8; 16],
        head: u64,
        need: Vec<String>,
        key: Option<[u8; 16]>,
    },
    Unchanged {
        head: u64,
        id: String,
    },
    Busy,
    Failed {
        message: String,
    },
    Anchors(Vec<AnchorInfo>),
    Listing {
        head: u64,
        entries: Vec<EntryInfo>,
    },
    Ok,
    Tree {
        head: u64,
        id: String,
        now: i64,
        files: Vec<TreeFile>,
    },
    Committed {
        head: u64,
    },
    Rejected {
        paths: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeFile {
    pub path: String,
    pub entry: WireEntry,
    pub edit_ms: i64,
    pub writer: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorInfo {
    pub key: String,
    pub path: String,
    pub user: String,
    pub share: bool,
    pub head: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryInfo {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadEvent {
    pub anchor_key: String,
    pub head: u64,
    pub writer: String,
}

#[must_use]
pub fn rpc_key(server_id: &str) -> String {
    format!("sinkd/v1/{server_id}/rpc")
}

#[must_use]
pub fn event_key(server_id: &str, anchor_key: &str) -> String {
    format!("sinkd/v1/{server_id}/events/{anchor_key}")
}

#[must_use]
pub fn events_selector(server_id: &str) -> String {
    format!("sinkd/v1/{server_id}/events/**")
}

#[must_use]
pub fn up_key(server_id: &str) -> String {
    format!("sinkd/v1/{server_id}/up")
}

pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, String> {
    postcard::to_allocvec(value).map_err(|e| e.to_string())
}

pub fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    postcard::from_bytes(bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip() {
        let req = Request {
            version: VERSION,
            client_id: "abc".to_string(),
            secret: [7; 32],
            body: Body::Push {
                name: "~/notes".to_string(),
                changes: vec![Change {
                    path: "a.txt".into(),
                    base: None,
                    new: Some(WireEntry {
                        kind: 0,
                        hash: [1; 32],
                        size: 3,
                        exec: false,
                        target: String::new(),
                    }),
                    age_ms: 4,
                }],
                encryption: false,
            },
        };
        let bytes = encode(&req).expect("encode");
        let back: Request = decode(&bytes).expect("decode");
        assert_eq!(back, req);
    }

    #[test]
    fn watch_and_drop_roundtrip() {
        let watch = Request {
            version: VERSION,
            client_id: "abc".to_string(),
            secret: [7; 32],
            body: Body::Watch {
                host: "macbook".to_string(),
                anchors: vec![WatchAnchor {
                    name: "~/notes".to_string(),
                    path: "/data".to_string(),
                }],
            },
        };
        let bytes = encode(&watch).expect("encode");
        let back: Request = decode(&bytes).expect("decode");
        assert_eq!(back, watch);

        let drop = Request {
            version: VERSION,
            client_id: "abc".to_string(),
            secret: [7; 32],
            body: Body::Drop {
                name: "~/notes".to_string(),
                delete: true,
            },
        };
        let bytes = encode(&drop).expect("encode");
        let back: Request = decode(&bytes).expect("decode");
        assert_eq!(back, drop);
        assert_eq!(
            decode::<Reply>(&encode(&Reply::Ok).unwrap()).unwrap(),
            Reply::Ok
        );
        let tree = Reply::Tree {
            head: 2,
            id: "abc".into(),
            now: 9,
            files: vec![TreeFile {
                path: "note.txt".into(),
                entry: WireEntry {
                    kind: 0,
                    hash: [2; 32],
                    size: 3,
                    exec: false,
                    target: String::new(),
                },
                edit_ms: 9,
                writer: "hub".into(),
            }],
        };
        assert_eq!(decode::<Reply>(&encode(&tree).unwrap()).unwrap(), tree);
    }

    #[test]
    fn keys_are_stable() {
        assert_eq!(rpc_key("s"), "sinkd/v1/s/rpc");
        assert_eq!(event_key("s", "tony/a"), "sinkd/v1/s/events/tony/a");
        assert_eq!(up_key("s"), "sinkd/v1/s/up");
    }
}
