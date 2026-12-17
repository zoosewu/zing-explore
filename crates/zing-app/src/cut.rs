//! 剪下的項目（`file.cut`）：清單、縮圖、樹狀列畫成半透明（與隱藏檔相同），直到剪貼簿換掉為止
//! （貼上、複製了別的東西），與檔案總管相同。
//!
//! 每個視窗一份相同的：剪下的視窗經 `hub::Shared::Cut` 轉送、新視窗以 `hub::Inherit` 接手。
//! 剪貼簿改變時（`WM_CLIPBOARDUPDATE`）由剪下的視窗問它的 ShellHost（放上剪貼簿的執行緒）資料物件是否還在剪貼簿上
//! （`OleIsCurrentClipboard`），不在就清掉並轉送。不用剪貼簿的序號：其他程式讀取延遲產生的格式時序號也可能改變。

use std::collections::{HashMap, HashSet};
use zing_core::path;

use crate::app::App;
use crate::hub::Shared;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CutMarks {
    /// 上層資料夾（小寫）→ 名稱（小寫）
    by_dir: HashMap<String, HashSet<String>>,
}

impl CutMarks {
    pub fn new(paths: &[String]) -> Self {
        let mut by_dir: HashMap<String, HashSet<String>> = HashMap::new();
        for p in paths {
            let Some(dir) = path::parent(p) else { continue };
            by_dir.entry(dir.to_lowercase()).or_default().insert(path::file_name(p).to_lowercase());
        }
        Self { by_dir }
    }

    pub fn is_empty(&self) -> bool {
        self.by_dir.is_empty()
    }

    /// 資料夾 `dir` 中剪下的名稱（小寫）；清單每一幀只查一次
    pub fn in_dir(&self, dir: &str) -> Option<&HashSet<String>> {
        if self.by_dir.is_empty() {
            return None;
        }
        self.by_dir.get(&dir.to_lowercase())
    }

    /// `set` 是 `in_dir` 的結果
    pub fn has(set: Option<&HashSet<String>>, name: &str) -> bool {
        set.is_some_and(|s| s.contains(&name.to_lowercase()))
    }

    pub fn contains(&self, full: &str) -> bool {
        let Some(dir) = path::parent(full) else { return false };
        Self::has(self.in_dir(&dir), path::file_name(full))
    }
}

impl App {
    /// 這個視窗剪下了 `paths`（ShellHost 已放上剪貼簿）
    pub fn on_cut_marked(&mut self, paths: &[String]) {
        self.set_cut(CutMarks::new(paths));
    }

    /// `WM_CLIPBOARDUPDATE`：只有剪下的視窗問（資料物件在它的 ShellHost）
    pub fn on_clipboard_update(&mut self) {
        if self.cut_here && !self.cut.is_empty() {
            self.shell_host.submit(crate::shellhost::ShellJob::CheckCut);
        }
    }

    /// 剪下的項目已不在剪貼簿上；剪下的視窗關閉時也清掉（資料物件跟著它的 ShellHost 結束）
    pub fn clear_cut(&mut self) {
        if self.cut_here && !self.cut.is_empty() {
            self.set_cut(CutMarks::default());
        }
    }

    /// 其他視窗剪下了，或清掉了
    pub fn on_shared_cut(&mut self, marks: CutMarks) {
        self.cut = marks;
        self.cut_here = false;
        self.invalidate();
    }

    fn set_cut(&mut self, marks: CutMarks) {
        self.cut = marks;
        self.cut_here = !self.cut.is_empty();
        self.broadcast(Shared::Cut(self.cut.clone()));
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_by_folder_ignoring_case() {
        let m = CutMarks::new(&[r"D:\資料\A.txt".into(), r"D:\資料\子資料夾".into(), r"E:\x".into()]);
        assert!(m.contains(r"d:\資料\a.TXT"));
        assert!(m.contains(r"D:\資料\子資料夾"));
        assert!(!m.contains(r"D:\資料\b.txt"));
        assert!(!m.contains(r"D:\其他\A.txt"));
        let set = m.in_dir(r"D:\資料");
        assert!(CutMarks::has(set, "a.txt") && !CutMarks::has(set, "x"));
        assert!(m.in_dir(r"D:\").is_none());
        assert!(CutMarks::default().is_empty() && !CutMarks::default().contains(r"D:\資料\A.txt"));
    }
}
