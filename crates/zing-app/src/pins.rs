//! 置頂（`file.pin`，資料與規則在 `zing_core::pins`）：目前資料夾中選取的項目永遠排在最前面。
//!
//! 記錄在 `Session::pins`（session.toml），所有視窗共用（`Shared::Pins`、`Inherit`）。每個分頁載入時（`App::load`）
//! 拿到自己資料夾的名稱，產生 `view` 時移到最前面（`Tab::fill_view`），所以清單、縮圖、鍵盤與選取都一致。

use zing_core::path;
use zing_core::text::NameSet;

use crate::app::{App, Focus};
use crate::hub::Shared;

impl App {
    /// 現在的位置不能置頂的原因
    pub fn pin_disabled(&self) -> Option<&'static str> {
        let dir = &self.tab().path;
        if self.focus == Focus::Tree {
            Some(tr!("只能對清單中的項目這樣做"))
        } else if dir.is_empty() {
            Some(tr!("「此電腦」不能置頂項目"))
        } else if zing_core::archive::is_inside(dir) {
            Some(tr!("壓縮檔裡不能置頂項目"))
        } else {
            None
        }
    }

    /// 選取的項目都已置頂（選單顯示「取消置頂」）
    pub fn targets_pinned(&self) -> bool {
        let tab = self.tab();
        let targets = tab.targets();
        tab.pinned > 0 && !targets.is_empty() && targets.into_iter().all(|e| tab.is_pinned(e))
    }

    /// 命令 `file.pin`：都已置頂就取消，否則全部置頂。捲動位置不動，可以接著處理附近的項目
    pub fn toggle_pins(&mut self) -> Result<(), String> {
        if let Some(why) = self.pin_disabled() {
            return Err(why.into());
        }
        let names: Vec<String> = self.tab().target_paths().iter().map(|p| path::file_name(p).to_string()).collect();
        if names.is_empty() {
            return Err(tr!("請先選取項目").into());
        }
        let pin = !self.targets_pinned();
        let dir = self.tab().path.clone();
        self.session.pins.set(&dir, &names, pin);
        self.pins_changed(&[]);
        let n = names.len();
        // 項目移到最上面，不一定在畫面上
        self.set_status(if pin { tr!("已置頂 {n} 個項目", n) } else { tr!("已取消置頂 {n} 個項目", n) }, false);
        Ok(())
    }

    /// 檔案作業讓項目換了路徑：記錄跟著換。`dirs` 是接著會重新整理的資料夾
    pub fn relocate_pins(&mut self, moves: &[(String, String)], dirs: &[String]) {
        if self.session.pins.relocate(moves) {
            self.pins_changed(dirs);
        }
    }

    pub fn on_shared_pins(&mut self, pins: zing_core::pins::Pins) {
        self.session.pins = pins;
        self.apply_pins(&[]);
    }

    fn pins_changed(&mut self, refreshing: &[String]) {
        self.apply_pins(refreshing);
        self.save_session();
        self.broadcast(Shared::Pins(self.session.pins.clone()));
    }

    /// 每個分頁換上新的置頂名稱。`refreshing` 的資料夾等重新整理完成才重排（清單裡還是舊名稱，先排會跳一下）
    fn apply_pins(&mut self, refreshing: &[String]) {
        let show_hidden = self.show_hidden;
        for tab in self.panes.iter_mut().flat_map(|p| &mut p.tabs) {
            if tab.set_pins(NameSet::new(self.session.pins.names(&tab.path))) && !refreshing.iter().any(|d| d.eq_ignore_ascii_case(&tab.path)) {
                tab.rebuild_view(show_hidden);
            }
        }
        self.invalidate();
    }
}
