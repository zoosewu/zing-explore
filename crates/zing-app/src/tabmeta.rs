//! 分頁自訂的外觀（`settings::TabLook`，存在 session.toml）：
//! - 名稱：`tab.rename`（分頁的右鍵選單、雙擊分頁文字）在分頁上直接輸入；換資料夾時保留，清空就回到資料夾名稱
//!   （提示仍顯示完整路徑）。
//! - 顏色：`tab.color`（右鍵選單的子選單）：八個預設色、「自訂…」（系統的選色對話框）、「無」；畫成分頁底部的一條色線。
//!
//! 外觀跟著分頁走：關閉後重新開啟（`ClosedTab`）、拖到另一個視窗（`TabDrop`）、移到新視窗都帶著。

use zing_core::theme::Color;

use crate::app::{App, Modal};
use crate::edit::EditKind;
use crate::gfx::Rect;
use crate::menu::{Action, MenuItem};

/// 分頁的預設色：（名稱, 顏色）
pub const TAB_COLORS: [(&str, u32); 8] = [
    (tr_key!("紅"), 0xe5484d),
    (tr_key!("橙"), 0xf76b15),
    (tr_key!("黃"), 0xf2c230),
    (tr_key!("綠"), 0x30a46c),
    (tr_key!("青"), 0x12a594),
    (tr_key!("藍"), 0x0090ff),
    (tr_key!("紫"), 0x8e4ec6),
    (tr_key!("灰"), 0x8b8d98),
];

impl App {
    /// `tab.rename`：有名稱就設定（空字串還原成資料夾名稱），沒有就在分頁上直接輸入
    pub fn tab_rename(&mut self, name: Option<&str>) {
        match name {
            Some(n) => self.set_tab_title(n),
            None => self.begin_tab_rename(),
        }
    }

    pub fn set_tab_title(&mut self, name: &str) {
        self.tab_mut().look.title = name.trim().to_string();
        self.invalidate();
    }

    /// 使用中的分頁在分頁列上的位置
    fn active_tab_rect(&mut self) -> Option<(Rect, Rect)> {
        self.layout = self.compute_layout();
        let p = self.active_pane;
        let pl = self.layout.panes.get(p)?;
        let t = self.panes[p].active;
        Some((*pl.tabs.get(t)?, *pl.tab_close.get(t)?))
    }

    /// 在使用中的分頁上開啟輸入框（文字是目前的名稱）
    fn begin_tab_rename(&mut self) {
        let Some((r, close)) = self.active_tab_rect() else { return };
        let text_r = if self.panes[self.active_pane].tabs.len() > 1 { close.l - 2.0 } else { r.r - 6.0 };
        let box_r = Rect::new(r.l + 26.0, r.t + 3.0, text_r.max(r.l + 80.0), r.b - 3.0);
        let text = self.tab().title();
        let len = text.encode_utf16().count();
        let tab = self.tab().id;
        crate::window::begin_edit(self, box_r, &text, len, EditKind::TabRename { tab });
    }

    /// 輸入框確定：分頁還在才改（輸入中分頁可能被關閉）
    pub fn commit_tab_rename(&mut self, tab: crate::services::TabId, text: &str) {
        if let Some((p, t)) = self.find_tab(tab) {
            self.panes[p].tabs[t].look.title = text.trim().to_string();
        }
    }

    /// `tab.color`：`#rrggbb` 或 `none`；沒有給就開啟色票選單
    pub fn tab_color(&mut self, color: Option<&str>) -> Result<(), String> {
        let Some(v) = color else {
            let items = self.tab_color_items();
            if let Some((r, _)) = self.active_tab_rect() {
                self.open_menu(items, r);
            }
            return Ok(());
        };
        let c = match v.trim() {
            "" | "none" => None,
            hex => Some(Color::parse(hex)?),
        };
        self.tab_mut().look.color = c;
        self.invalidate();
        Ok(())
    }

    /// 色票選單（右鍵選單的「分頁顏色」子選單也用這個）：八個預設色、自訂…、無
    pub fn tab_color_items(&self) -> Vec<MenuItem> {
        let cur = self.tab().look.color;
        let mut items: Vec<MenuItem> = TAB_COLORS
            .iter()
            .map(|&(label, rgb)| {
                let c = Color::rgb(rgb);
                let cmd = format!("tab.color --color={}", c.to_hex());
                MenuItem { swatch: Some(c), checked: cur == Some(c), ..MenuItem::new(zing_core::i18n::tr(label), Action::Exec(cmd)) }
            })
            .collect();
        items.push(MenuItem::separator());
        let custom = cur.filter(|c| !TAB_COLORS.iter().any(|&(_, rgb)| Color::rgb(rgb) == *c));
        items.push(MenuItem { swatch: custom, checked: custom.is_some(), ..MenuItem::new(tr!("自訂…"), Action::TabColorPick) });
        items.push(MenuItem { checked: cur.is_none(), ..MenuItem::new(tr!("無"), Action::Exec("tab.color --color=none".into())) });
        items
    }

    /// 「自訂…」：系統的選色對話框（釋放 App 借用後執行）
    pub fn pick_tab_color(&mut self) {
        let initial = self.tab().look.color.map_or_else(|| Color::rgb(TAB_COLORS[0].1).to_hex(), |c| c.to_hex());
        self.modal = Some(Modal::PickTabColor { initial });
    }
}
