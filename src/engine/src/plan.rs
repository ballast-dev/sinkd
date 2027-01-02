//! Three-way plan on content hashes. Newest edit wins; a tie keeps the hub copy.

use std::collections::{BTreeMap, BTreeSet};

use crate::entry::Entry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Local,
    Hub,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Keep,
    Pull,
    Push,
    DeleteLocal,
    DeleteHub,
    Conflict { keep_local: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    pub path: String,
    pub action: Action,
}

/// A missing name is not a delete when the other spelling is present.
#[must_use]
pub fn case_shadow(path: &str, side: &BTreeMap<String, Entry>) -> bool {
    if side.contains_key(path) {
        return false;
    }
    let fold = path.to_lowercase();
    side.keys().any(|other| other.to_lowercase() == fold)
}

#[must_use]
pub fn plan(
    base: &BTreeMap<String, Entry>,
    local: &BTreeMap<String, Entry>,
    hub: &BTreeMap<String, Entry>,
    local_age: &BTreeMap<String, u64>,
    hub_age: &BTreeMap<String, u64>,
) -> Vec<PlanItem> {
    let mut paths: BTreeSet<String> = BTreeSet::new();
    paths.extend(base.keys().cloned());
    paths.extend(local.keys().cloned());
    paths.extend(hub.keys().cloned());
    let mut out = Vec::new();
    for path in paths {
        if case_shadow(&path, local) || case_shadow(&path, hub) {
            continue;
        }
        let action = decide(
            base.get(&path),
            local.get(&path),
            hub.get(&path),
            local_age.get(&path).copied().unwrap_or(0),
            hub_age.get(&path).copied().unwrap_or(0),
        );
        if action != Action::Keep {
            out.push(PlanItem { path, action });
        }
    }
    out
}

#[must_use]
pub fn decide(
    base: Option<&Entry>,
    local: Option<&Entry>,
    hub: Option<&Entry>,
    local_age: u64,
    hub_age: u64,
) -> Action {
    if same(local, hub) {
        return Action::Keep;
    }
    let local_changed = !same(local, base);
    let hub_changed = !same(hub, base);
    match (local_changed, hub_changed) {
        (false, false) => Action::Keep,
        (false, true) => take_hub(hub),
        (true, false) => take_local(local),
        (true, true) => both_changed(local, hub, local_age, hub_age),
    }
}

fn both_changed(
    local: Option<&Entry>,
    hub: Option<&Entry>,
    local_age: u64,
    hub_age: u64,
) -> Action {
    match (local, hub) {
        (Some(_), None) => Action::Push,
        (None, Some(_)) => Action::Pull,
        (Some(_), Some(_)) => Action::Conflict {
            // Smaller age is newer. Exact tie keeps the hub copy.
            keep_local: local_age < hub_age,
        },
        (None, None) => Action::Keep,
    }
}

fn take_hub(hub: Option<&Entry>) -> Action {
    if hub.is_some() {
        Action::Pull
    } else {
        Action::DeleteLocal
    }
}

fn take_local(local: Option<&Entry>) -> Action {
    if local.is_some() {
        Action::Push
    } else {
        Action::DeleteHub
    }
}

fn same(left: Option<&Entry>, right: Option<&Entry>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => a.same_content(b),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{hash_bytes, Entry};

    fn file(body: &str) -> Entry {
        Entry::file(hash_bytes(body.as_bytes()), body.len() as u64, false)
    }

    #[test]
    fn every_base_local_hub_combo() {
        let base = file("base");
        let local = file("local");
        let hub = file("hub");
        assert_eq!(
            decide(Some(&base), Some(&base), Some(&base), 1, 1),
            Action::Keep
        );
        assert_eq!(
            decide(Some(&base), Some(&base), Some(&hub), 1, 1),
            Action::Pull
        );
        assert_eq!(
            decide(Some(&base), Some(&local), Some(&base), 1, 1),
            Action::Push
        );
        assert_eq!(decide(Some(&base), None, Some(&base), 1, 1), Action::DeleteHub);
        assert_eq!(
            decide(Some(&base), Some(&base), None, 1, 1),
            Action::DeleteLocal
        );
        assert_eq!(decide(Some(&base), Some(&local), None, 1, 1), Action::Push);
        assert_eq!(decide(Some(&base), None, Some(&hub), 1, 1), Action::Pull);
        assert_eq!(
            decide(Some(&base), Some(&local), Some(&hub), 5, 9),
            Action::Conflict { keep_local: true }
        );
        assert_eq!(
            decide(Some(&base), Some(&local), Some(&hub), 9, 5),
            Action::Conflict { keep_local: false }
        );
        assert_eq!(
            decide(Some(&base), Some(&local), Some(&hub), 4, 4),
            Action::Conflict { keep_local: false }
        );
        assert_eq!(decide(None, Some(&local), Some(&local), 1, 1), Action::Keep);
        assert_eq!(decide(None, Some(&local), None, 1, 1), Action::Push);
        assert_eq!(decide(None, None, Some(&hub), 1, 1), Action::Pull);
    }

    #[test]
    fn case_shadow_skips_the_missing_spelling() {
        let mut local = BTreeMap::new();
        local.insert("Readme".into(), file("a"));
        assert!(case_shadow("readme", &local));
        assert!(!case_shadow("Readme", &local));
    }
}
