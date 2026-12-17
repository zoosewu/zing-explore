//! 拖曳檔案時停在資料夾上一下就打開它（與檔案總管、Finder 相同），不必先放開再進去：
//! 清單的資料夾進入、樹狀列的節點展開、其他分頁切換過去、網址列的那一層前往。
//!
//! 放置目標每次 DragOver 經 `App::drop_target_at` 告訴這裡游標下的對象（`spring_hover`），
//! 對象改變就重新計時；計時到了（`TIMER_SPRING`）還是同一個就打開。拖曳離開或放下時取消。

use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::app::{App, TIMER_SPRING};

/// 停多久才打開（太短會在經過時誤開）
const DELAY_MS: u32 = 700;

/// 拖曳中游標下可以打開的對象
#[derive(Clone, Debug, PartialEq)]
pub enum Spring {
    /// 窗格 p 清單中的資料夾
    Folder(usize, String),
    /// 樹狀列收合中的節點
    Tree(String),
    /// 窗格 p 的第 t 個分頁（不是使用中的）
    Tab(usize, usize),
    /// 網址列的某一層（目前的資料夾除外）
    Crumb(String),
}

impl App {
    /// 拖曳中游標下的對象（None：沒有、拖曳離開或放下了）
    pub fn spring_hover(&mut self, target: Option<Spring>) {
        if target == self.spring {
            return;
        }
        self.spring = target;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_SPRING);
            if self.spring.is_some() {
                SetTimer(Some(self.hwnd), TIMER_SPRING, DELAY_MS, None);
            }
        }
    }

    /// 停得夠久了：打開游標下的對象。之後游標下的東西換了，下一次 DragOver 重新開始計時
    pub fn spring_fire(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_SPRING);
        }
        let Some(target) = self.spring.take() else { return };
        // 標示的列屬於打開前的畫面；下一次 DragOver 重新標示
        self.drop_hover = None;
        self.drop_tab = None;
        match target {
            Spring::Folder(p, path) => {
                if p < self.panes.len() {
                    self.active_pane = p;
                    self.navigate(p, path, true);
                }
            }
            Spring::Crumb(path) => {
                let p = self.active_pane;
                self.navigate(p, path, true);
            }
            Spring::Tree(path) => {
                if let Some(i) = self.tree.find(&path).filter(|&i| !self.tree.nodes[i].expanded) {
                    self.toggle_tree_node(i);
                }
            }
            Spring::Tab(p, t) => {
                if self.panes.get(p).is_some_and(|pane| t < pane.tabs.len()) {
                    self.active_pane = p;
                    self.panes[p].active = t;
                    self.sync_tree();
                    self.invalidate();
                }
            }
        }
    }
}
