//! Three-way merge of one file: last synced, this device, and the hub.

use crate::manifest::FileMeta;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Already the same on both sides.
    Keep,
    /// Hub changed and this device did not. Take the hub copy, or delete locally.
    TakeHub,
    /// This device changed and the hub did not. Push later.
    TakeLocal,
    /// Both sides changed. Keep the newer file and save the other.
    Conflict { keep_local: bool },
}

/// `base` is the last synced copy. Missing means the file was absent.
#[must_use]
pub fn decide(base: Option<FileMeta>, local: Option<FileMeta>, hub: Option<FileMeta>) -> Decision {
    if local == hub {
        return Decision::Keep;
    }
    let local_changed = local != base;
    let hub_changed = hub != base;
    match (local_changed, hub_changed) {
        (false, false) => Decision::Keep,
        (false, true) => Decision::TakeHub,
        (true, false) => Decision::TakeLocal,
        (true, true) => match (local, hub) {
            // Edit wins over delete.
            (Some(_), None) | (None, Some(_)) => {
                if local.is_some() {
                    Decision::TakeLocal
                } else {
                    Decision::TakeHub
                }
            }
            (Some(local), Some(hub)) => Decision::Conflict {
                keep_local: local.mtime > hub.mtime,
            },
            (None, None) => Decision::Keep,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{decide, Decision};
    use crate::manifest::FileMeta;

    fn meta(size: u64, mtime: i64) -> FileMeta {
        FileMeta { size, mtime }
    }

    #[test]
    fn one_side_or_the_other() {
        let base = meta(1, 10);
        assert_eq!(decide(Some(base), Some(base), Some(base)), Decision::Keep);
        assert_eq!(
            decide(Some(base), Some(base), Some(meta(2, 11))),
            Decision::TakeHub
        );
        assert_eq!(
            decide(Some(base), Some(meta(2, 11)), Some(base)),
            Decision::TakeLocal
        );
        assert_eq!(decide(Some(base), None, Some(base)), Decision::TakeLocal);
        assert_eq!(decide(Some(base), Some(base), None), Decision::TakeHub);
    }

    #[test]
    fn both_changed_keeps_the_edit_and_the_newer_file() {
        let base = meta(1, 10);
        assert_eq!(
            decide(Some(base), Some(meta(2, 12)), None),
            Decision::TakeLocal
        );
        assert_eq!(
            decide(Some(base), None, Some(meta(2, 12))),
            Decision::TakeHub
        );
        assert_eq!(
            decide(Some(base), Some(meta(2, 20)), Some(meta(3, 15))),
            Decision::Conflict { keep_local: true }
        );
        assert_eq!(
            decide(Some(base), Some(meta(2, 12)), Some(meta(3, 15))),
            Decision::Conflict { keep_local: false }
        );
        assert_eq!(
            decide(None, Some(meta(1, 5)), Some(meta(1, 5))),
            Decision::Keep
        );
    }
}
