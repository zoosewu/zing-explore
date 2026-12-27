//! 置頂：某個資料夾中永遠排在最前面的項目（`file.pin`）。
//!
//! 記錄是「資料夾 → 名稱」，存在 session.toml。排序不看置頂：排序與篩選完成後才把置頂的移到最前面
//! （`NameSet::bring_to_front`），彼此仍依目前的排序。項目被刪除、移走時記錄留著，復原之後仍是置頂。

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::path;
use crate::text::NameSet;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Pins {
    /// 資料夾的完整路徑（小寫）→ 置頂的名稱
    dirs: BTreeMap<String, Vec<String>>,
}

impl Pins {
    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty()
    }

    /// 資料夾 `dir` 中置頂的名稱（可能包含已經不在的項目）
    pub fn names(&self, dir: &str) -> &[String] {
        self.dirs.get(&dir.to_lowercase()).map_or(&[], Vec::as_slice)
    }

    /// 置頂或取消置頂 `dir` 中的項目
    pub fn set(&mut self, dir: &str, names: &[String], pinned: bool) {
        let key = dir.to_lowercase();
        if pinned {
            add(self.dirs.entry(key).or_default(), names.iter().cloned());
        } else if let Some(list) = self.dirs.get_mut(&key) {
            let gone = NameSet::new(names);
            list.retain(|n| !gone.contains_str(n));
            if list.is_empty() {
                self.dirs.remove(&key);
            }
        }
    }

    /// 項目換了路徑（舊的, 新的完整路徑）：同一個資料夾裡改名的跟著換名稱，改名或移走的資料夾底下的記錄跟著換路徑。
    /// 同時套用（名稱互換也正確）。回傳有沒有改變
    pub fn relocate(&mut self, moves: &[(String, String)]) -> bool {
        if self.dirs.is_empty() || moves.is_empty() {
            return false;
        }
        let map: HashMap<String, &str> = moves.iter().map(|(old, new)| (old.to_lowercase(), new.as_str())).collect();
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (dir, names) in &self.dirs {
            let renamed = names.iter().map(|n| match map.get(&path::join(dir, n).to_lowercase()) {
                Some(new) if path::parent(new).is_some_and(|p| p.to_lowercase() == *dir) => path::file_name(new).to_string(),
                _ => n.clone(),
            });
            add(out.entry(moved_dir(dir, &map)).or_default(), renamed);
        }
        let changed = out != self.dirs;
        self.dirs = out;
        changed
    }
}

fn add(list: &mut Vec<String>, names: impl Iterator<Item = String>) {
    let mut have = NameSet::new(list);
    list.extend(names.filter(|n| have.insert(n)));
}

/// `dir`（小寫）或它的上層換了路徑時的新路徑（小寫）
fn moved_dir(dir: &str, map: &HashMap<String, &str>) -> String {
    let ends = std::iter::once(dir.len()).chain(dir.rmatch_indices('\\').map(|(i, _)| i));
    for end in ends {
        if let Some(new) = map.get(&dir[..end]) {
            return format!("{}{}", new.to_lowercase(), &dir[end..]);
        }
    }
    dir.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn mv(old: &str, new: &str) -> (String, String) {
        (old.into(), new.into())
    }

    #[test]
    fn set_ignores_case_and_drops_empty_folders() {
        let mut p = Pins::default();
        p.set(r"D:\Work", &s(&["A.txt", "b"]), true);
        p.set(r"d:\work", &s(&["a.TXT", "c"]), true);
        assert_eq!(p.names(r"D:\WORK"), s(&["A.txt", "b", "c"]));
        p.set(r"D:\work", &s(&["a.txt", "B", "C"]), false);
        assert!(p.is_empty());
        p.set(r"D:\work", &s(&["x"]), false);
        assert!(p.is_empty());
    }

    #[test]
    fn relocate_follows_renames_and_moved_folders() {
        let mut p = Pins::default();
        p.set(r"D:\a", &s(&["x", "y", "子"]), true);
        p.set(r"D:\a\子\深", &s(&["n.txt"]), true);
        p.set(r"D:\ab", &s(&["z"]), true);
        // 名稱互換，資料夾改名：底下的記錄跟著走
        assert!(p.relocate(&[mv(r"D:\a\x", r"D:\a\y"), mv(r"D:\A\y", r"D:\a\x"), mv(r"D:\a\子", r"D:\a\新")]));
        assert_eq!(p.names(r"D:\a"), s(&["y", "x", "新"]));
        assert_eq!(p.names(r"D:\a\新\深"), s(&["n.txt"]));
        // 上層移走；名稱開頭相同的資料夾不受影響
        assert!(p.relocate(&[mv(r"D:\a", r"E:\備份\a")]));
        assert_eq!(p.names(r"E:\備份\a\新\深"), s(&["n.txt"]));
        assert_eq!(p.names(r"D:\ab"), s(&["z"]));
        assert!(!p.relocate(&[mv(r"D:\別的", r"D:\別的2")]));
    }

    #[test]
    fn moved_out_item_stays_recorded_for_undo() {
        let mut p = Pins::default();
        p.set(r"D:\", &s(&["f"]), true);
        assert!(!p.relocate(&[mv(r"D:\f", r"D:\x\f")]));
        assert_eq!(p.names(r"D:\"), s(&["f"]));
        assert!(p.names(r"D:\x").is_empty());
    }
}
