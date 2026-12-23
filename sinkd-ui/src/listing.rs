//! Hub listing display: sort, crumbs, sizes. Wire types come from `sinkd_proto`.

use sinkd_client::{AnchorInfo, EntryInfo};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubAnchor {
    pub key: String,
    pub path: String,
    pub user: String,
    pub share: bool,
    pub head: u64,
}

impl From<AnchorInfo> for HubAnchor {
    fn from(anchor: AnchorInfo) -> Self {
        Self {
            key: anchor.key,
            path: anchor.path,
            user: anchor.user,
            share: anchor.share,
            head: anchor.head,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubEntry {
    pub dir: bool,
    pub name: String,
    pub size: u64,
    pub mtime: i64,
}

impl From<EntryInfo> for HubEntry {
    fn from(entry: EntryInfo) -> Self {
        Self {
            dir: entry.dir,
            name: entry.name,
            size: entry.size,
            mtime: entry.mtime,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubDir {
    pub head: u64,
    pub entries: Vec<HubEntry>,
}

pub fn child(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

pub fn parent(dir: &str) -> Option<&str> {
    if dir.is_empty() {
        None
    } else {
        Some(dir.rsplit_once('/').map(|(head, _)| head).unwrap_or(""))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Size,
    Modified,
}

/// Folders always come first, whichever way the rest is sorted.
pub fn sort_entries(entries: &mut [HubEntry], key: SortKey, ascending: bool) {
    entries.sort_by(|a, b| {
        let by = match key {
            SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Modified => a.mtime.cmp(&b.mtime),
        }
        .then_with(|| a.name.cmp(&b.name));
        b.dir
            .cmp(&a.dir)
            .then(if ascending { by } else { by.reverse() })
    });
}

/// The last segment of a path, for labels. Falls back to the whole path for `/`.
pub fn base_name(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

/// Visible crumbs plus any middle segments folded into `...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrumbTrail {
    Full(Vec<(String, String)>),
    Collapsed {
        head: Vec<(String, String)>,
        hidden: Vec<(String, String)>,
        tail: Vec<(String, String)>,
    },
}

/// Keep `hub`, the anchor, and the last three. Fold the middle once the trail is longer than six.
pub fn collapse_trail(trail: Vec<(String, String)>) -> CrumbTrail {
    const HEAD: usize = 2;
    const TAIL: usize = 3;
    if trail.len() <= HEAD + TAIL + 1 || trail.len() <= HEAD {
        return CrumbTrail::Full(trail);
    }
    let split = trail.len() - TAIL;
    CrumbTrail::Collapsed {
        head: trail[..HEAD].to_vec(),
        hidden: trail[HEAD..split].to_vec(),
        tail: trail[split..].to_vec(),
    }
}

/// The anchor root followed by one crumb per folder, each with the `dir` that jumps there.
pub fn crumbs(root: &str, dir: &str) -> Vec<(String, String)> {
    let mut out = vec![(root.to_string(), String::new())];
    let mut at = String::new();
    for part in dir.split('/').filter(|part| !part.is_empty()) {
        at = child(&at, part);
        out.push((part.to_string(), at.clone()));
    }
    out
}

pub fn size_text(bytes: u64) -> String {
    const UNIT: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < 3 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNIT[unit])
    }
}

pub fn stamp(secs: i64) -> String {
    if secs <= 0 {
        return "-".into();
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    (y, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_a_known_stamp() {
        assert_eq!(child("", "photos"), "photos");
        assert_eq!(child("photos", "a"), "photos/a");
        assert_eq!(parent(""), None);
        assert_eq!(parent("photos"), Some(""));
        assert_eq!(parent("photos/a"), Some("photos"));
        assert_eq!(stamp(1_700_000_000), "2023-11-14 22:13");
    }

    #[test]
    fn folders_first_then_the_chosen_key() {
        let entry = |dir, name: &str, size| HubEntry {
            dir,
            name: name.into(),
            size,
            mtime: 0,
        };
        let mut entries = vec![
            entry(false, "b.txt", 1),
            entry(true, "Zed", 0),
            entry(false, "A.txt", 9),
            entry(true, "apps", 0),
        ];
        sort_entries(&mut entries, SortKey::Name, true);
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["apps", "Zed", "A.txt", "b.txt"]);
        sort_entries(&mut entries, SortKey::Size, false);
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["apps", "Zed", "A.txt", "b.txt"]);
        sort_entries(&mut entries, SortKey::Size, true);
        assert_eq!(entries[2].name, "b.txt");
    }

    #[test]
    fn collapse_folds_the_middle() {
        let trail: Vec<(String, String)> = ["hub", "a", "b", "c", "d", "e", "f"]
            .into_iter()
            .map(|name| (name.into(), name.into()))
            .collect();
        match collapse_trail(trail) {
            CrumbTrail::Collapsed { head, hidden, tail } => {
                assert_eq!(head[0].0, "hub");
                assert_eq!(head[1].0, "a");
                assert_eq!(hidden.len(), 2);
                assert_eq!(tail[0].0, "d");
            }
            other => panic!("expected collapse, got {other:?}"),
        }
        assert!(matches!(
            collapse_trail(vec![("hub".into(), String::new())]),
            CrumbTrail::Full(_)
        ));
    }

    #[test]
    fn crumbs_walk_down_from_the_root() {
        assert_eq!(base_name("/data/notes/"), "notes");
        assert_eq!(base_name("/"), "/");
        assert_eq!(crumbs("notes", ""), [("notes".into(), String::new())]);
        assert_eq!(
            crumbs("notes", "a/b"),
            [
                ("notes".into(), String::new()),
                ("a".into(), "a".into()),
                ("b".into(), "a/b".into()),
            ]
        );
    }
}
