//! Per-file, hash-verified, staged sync. File bytes move here.

mod apply;
mod bind;
mod client;
mod clock;
mod entry;
mod hub;
mod index;
mod jobs;
mod journal;
mod path;
mod plan;
mod transfer;

pub use apply::{cleanup_staging, recheck_displaced, stage_dir, ApplyError, Displaced, Staging};
pub use client::{ClientPass, PassReport};
pub use clock::{BootClock, Clock, FrozenClock};
pub use entry::{entry_from_path as entry_from_path_for_sim, hash_bytes, hash_file, Entry, Kind};
pub use hub::HubStore;
pub use jobs::{Cancel, Opts, Stats, TransferSide};
pub use journal::{CommitJournal, CommitOp};
pub use index::{index_path, scan, Index, ScanReport, StatKey};
pub use journal::{EditJournal, EditStamp};
pub use path::{safe_rel, write_through_symlink};
pub use plan::{case_shadow, plan, Action, PlanItem, Side};
pub use transfer::{get, hub_transfer, prepare_hub_stage, seed_delta, transfer};

/// Production probe. The simulator replaces this to inject faults.
pub trait Probe {
    fn step(&mut self, _name: &str) {}
}

/// No-op probe used by the real client and hub.
#[derive(Default)]
pub struct SilentProbe;

impl Probe for SilentProbe {}

/// The hub's answer while it is still working. Not a failure: ask again.
pub const HUB_BUSY: &str = "hub busy";

/// Byte movement and hub RPCs. Production uses Zenoh and reflect; the simulator copies files.
pub trait Link {
    fn tree(&mut self, name: &str, known_head: u64) -> Result<TreeReply, String>;
    /// `true` when something disappeared from the hub during the transfer.
    fn pull(&mut self, name: &str, paths: &[String], dest: &std::path::Path)
        -> Result<bool, String>;
    fn push(
        &mut self,
        name: &str,
        changes: &[PushChange],
        src: &std::path::Path,
    ) -> Result<PushNeed, String>;
    fn commit(&mut self, token: [u8; 16], paths: &[String]) -> Result<CommitReply, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeReply {
    Unchanged { head: u64, id: String },
    Busy,
    Tree {
        head: u64,
        id: String,
        now: i64,
        files: Vec<TreeFile>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFile {
    pub path: String,
    pub entry: Entry,
    pub edit_ms: i64,
    pub writer: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushChange {
    pub path: String,
    pub base: Option<[u8; 32]>,
    pub new: Option<Entry>,
    pub age_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushNeed {
    pub token: [u8; 16],
    pub need: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitReply {
    Committed { head: u64 },
    Rejected { paths: Vec<String> },
}
