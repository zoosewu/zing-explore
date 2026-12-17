//! 網址列右側的「⌄」：最近去過的資料夾（`nav.recent`）。
//! 記的是使用者看著的分頁第一次列舉成功的資料夾（打錯的路徑、背景還原的分頁不記），
//! 存在 session.toml，所有視窗共用（`Shared::Recent`）。

use crate::app::App;
use crate::menu::{Action, MenuItem};
use zing_core::tr;

/// 最多記幾個
pub const MAX: usize = 20;

/// 移到最前面（不分大小寫），最多保留 `MAX` 個
fn touch(list: &mut Vec<String>, path: &str) {
    list.retain(|p| !p.eq_ignore_ascii_case(path));
    list.insert(0, path.to_string());
    list.truncate(MAX);
}

impl App {
    /// 使用中的分頁第一次列舉完成：記進最近去過的資料夾（「此電腦」不記）
    pub fn remember_folder(&mut self, path: &str) {
        if path.is_empty() || self.session.recent_folders.first().is_some_and(|p| p.eq_ignore_ascii_case(path)) {
            return;
        }
        touch(&mut self.session.recent_folders, path);
        self.broadcast(crate::hub::Shared::Recent(self.session.recent_folders.clone()));
    }

    pub fn on_shared_recent(&mut self, list: Vec<String>) {
        self.session.recent_folders = list;
    }

    #[cfg(feature = "smoke")]
    pub fn recent_folders(&self) -> &[String] {
        &self.session.recent_folders
    }

    /// 「⌄」的選單：最近的在上面，目前的資料夾打勾
    pub fn open_recent_menu(&mut self) {
        let current = self.tab().path.clone();
        let mut items: Vec<MenuItem> = self
            .session
            .recent_folders
            .iter()
            .map(|p| MenuItem { checked: p.eq_ignore_ascii_case(&current), ..MenuItem::new(p.clone(), Action::Go(p.clone())) })
            .collect();
        if items.is_empty() {
            items.push(MenuItem { enabled: false, ..MenuItem::new(tr!("還沒有去過的資料夾"), Action::None) });
        }
        self.layout = self.compute_layout();
        let anchor = self.layout.recent;
        self.open_menu(items, anchor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_moves_to_front_ignoring_case_and_caps() {
        let mut list = vec![r"C:\a".to_string(), r"C:\b".to_string()];
        touch(&mut list, r"c:\B");
        assert_eq!(list, vec![r"c:\B".to_string(), r"C:\a".to_string()]);
        for i in 0..30 {
            touch(&mut list, &format!(r"D:\{i}"));
        }
        assert_eq!(list.len(), MAX);
        assert_eq!(list[0], r"D:\29");
    }
}
