//! 分頁自訂的外觀（`settings::TabLook`，存在 session.toml）：
//! - 名稱：`tab.rename`（分頁的右鍵選單、雙擊分頁文字）在分頁上直接輸入；換資料夾時保留，清空就回到資料夾名稱
//!   （提示仍顯示完整路徑）。
//! - 顏色：`tab.color`（右鍵選單的子選單）：八個預設色、「自訂…」（系統的選色對話框）、「無」；畫成分頁底部的一條色線。
//!
//! 外觀跟著分頁走：關閉後重新開啟（`ClosedTab`）、拖到另一個視窗（`TabDrop`）、移到新視窗都帶著。
//!
//! 群組（`Pane::groups`，排列規則在 `zing_core::tabgroup`）：同一個群組的分頁相鄰，前面有一個標籤（名稱、顏色）；
//! 點標籤收合／展開，拖標籤整組移動（同一個視窗、另一個視窗、拖出成新視窗），標籤的右鍵選單是 `group.*` 命令。
//! 分頁插入或移動後一律經 `settle_tab` 決定它的群組（插在群組中間就加入、拖出就離開），移走或關閉後經 `regroup`
//! 拿掉沒有分頁的群組。分頁底部的色線：分頁自己的顏色優先於群組的顏色。

use zing_core::tabgroup::{self, Group};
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
        self.tab_mut().look.color = parse_color(v)?;
        self.invalidate();
        Ok(())
    }

    /// 分頁的色票選單（右鍵選單的「分頁顏色」子選單也用這個）
    pub fn tab_color_items(&self) -> Vec<MenuItem> {
        color_items(self.tab().look.color, "tab.color")
    }

    /// 「自訂…」：系統的選色對話框（釋放 App 借用後執行），選好後執行 `cmd --color=#rrggbb`
    pub fn pick_color_for(&mut self, cmd: String, current: Option<Color>) {
        let initial = current.unwrap_or(Color::rgb(TAB_COLORS[0].1)).to_hex();
        self.modal = Some(Modal::PickTabColor { initial, cmd });
    }

    // ------------------------------------------------------------ 群組

    pub fn new_group_id(&mut self) -> u32 {
        let id = self.next_group_id;
        self.next_group_id += 1;
        id
    }

    /// 分頁插入或移動到 (p, t) 之後：釘選的分頁排回最左邊（`tabgroup::pinned_first`），
    /// 再依左右鄰居決定它的群組（`tabgroup::settle`；釘選的分頁不屬於群組），最後整理群組
    pub fn settle_tab(&mut self, p: usize, t: usize) {
        let Some(pane) = self.panes.get_mut(p) else { return };
        let pinned: Vec<bool> = pane.tabs.iter().map(|x| x.look.pinned).collect();
        let mut t = t;
        if let Some(order) = tabgroup::pinned_first(&pinned) {
            let mut slots: Vec<Option<crate::model::Tab>> = std::mem::take(&mut pane.tabs).into_iter().map(Some).collect();
            pane.tabs = order.iter().filter_map(|&i| slots[i].take()).collect();
            let at = |old: usize| order.iter().position(|&i| i == old).unwrap_or(old);
            pane.active = at(pane.active);
            t = at(t);
        }
        if t < pane.tabs.len() {
            let g = tabgroup::settle(&pane.tab_groups(), t);
            let tab = &mut pane.tabs[t];
            tab.look.group = g.filter(|id| !tab.look.pinned && pane.groups.iter().any(|x| x.id == *id));
        }
        self.regroup(p);
    }

    /// `tab.pin`：釘選或取消釘選使用中的分頁（釘選時離開群組）
    pub fn tab_pin(&mut self) {
        let p = self.active_pane;
        let t = self.panes[p].active;
        let look = &mut self.panes[p].tabs[t].look;
        look.pinned = !look.pinned;
        if look.pinned {
            look.group = None;
        }
        self.settle_tab(p, t);
        self.invalidate();
    }

    /// 拿掉沒有分頁的群組；分頁記著不存在的群組就清掉
    pub fn regroup(&mut self, p: usize) {
        let Some(pane) = self.panes.get_mut(p) else { return };
        let ids: Vec<u32> = pane.groups.iter().map(|g| g.id).collect();
        for tab in &mut pane.tabs {
            if tab.look.group.is_some_and(|g| !ids.contains(&g)) {
                tab.look.group = None;
            }
        }
        let used = pane.tab_groups();
        pane.groups.retain(|g| used.contains(&Some(g.id)));
    }

    /// `group.*` 命令的對象：`--id` 指定的群組，否則是使用中的分頁所屬的群組；（窗格, 群組編號）
    pub fn group_target(&self, id: Option<&str>) -> Result<(usize, u32), &'static str> {
        match id.map(|s| s.trim().parse::<u32>()) {
            Some(Ok(id)) => self.panes.iter().position(|p| p.groups.iter().any(|g| g.id == id)).map(|p| (p, id)).ok_or(tr!("找不到這個群組")),
            Some(Err(_)) => Err(tr!("群組的編號需為數字")),
            None => self.tab().look.group.map(|g| (self.active_pane, g)).ok_or(tr!("目前的分頁不在群組裡")),
        }
    }

    fn group_mut(&mut self, p: usize, id: u32) -> Option<&mut Group> {
        self.panes.get_mut(p)?.groups.iter_mut().find(|g| g.id == id)
    }

    /// `tab.group`：有 `id` 就加入那個群組（移到群組的最後），否則以使用中的分頁建立新群組
    pub fn tab_group(&mut self, id: Option<&str>) -> Result<(), String> {
        let p = self.active_pane;
        let t = self.panes[p].active;
        if self.panes[p].tabs[t].look.pinned {
            return Err(tr!("釘選的分頁不能加入群組").into());
        }
        match id {
            Some(_) => {
                let (gp, id) = self.group_target(id)?;
                if gp != p {
                    return Err(tr!("只能加入同一個窗格的群組").into());
                }
                let end = tabgroup::span(&self.panes[p].tab_groups(), id).map_or(t, |s| s.end);
                self.panes[p].tabs[t].look.group = Some(id);
                // 移到群組的最後（移動後由鄰居決定，所以先記好群組）
                let to = if end > t { end - 1 } else { end };
                if to != t {
                    let tab = self.panes[p].tabs.remove(t);
                    self.panes[p].tabs.insert(to, tab);
                    self.panes[p].active = to;
                }
                self.regroup(p);
            }
            None => {
                let id = self.new_group_id();
                let color = Color::rgb(TAB_COLORS[(id as usize + 4) % TAB_COLORS.len()].1);
                // 原本在群組中間時先移到那個群組的後面，新群組才不會切開它
                if let Some(old) = self.panes[p].tabs[t].look.group {
                    self.leave_group(p, t, old);
                }
                let t = self.panes[p].active;
                self.panes[p].groups.push(Group { id, color: Some(color), ..Default::default() });
                self.panes[p].tabs[t].look.group = Some(id);
                self.regroup(p);
            }
        }
        self.invalidate();
        Ok(())
    }

    /// `tab.ungroup`：使用中的分頁離開群組（移到群組的後面）
    pub fn tab_ungroup(&mut self) -> Result<(), String> {
        let p = self.active_pane;
        let t = self.panes[p].active;
        let id = self.panes[p].tabs[t].look.group.ok_or(tr!("目前的分頁不在群組裡"))?;
        self.leave_group(p, t, id);
        self.regroup(p);
        self.invalidate();
        Ok(())
    }

    /// 分頁離開群組：移到群組的最後一個後面（群組才不會被切開），成為使用中的分頁
    fn leave_group(&mut self, p: usize, t: usize, id: u32) {
        let pane = &mut self.panes[p];
        let end = tabgroup::span(&pane.tab_groups(), id).map_or(t + 1, |s| s.end);
        let mut tab = pane.tabs.remove(t);
        tab.look.group = None;
        let to = end - 1;
        pane.tabs.insert(to, tab);
        pane.active = to;
    }

    /// `group.rename`：有名稱就設定，沒有就在標籤上直接輸入
    pub fn group_rename(&mut self, id: Option<&str>, name: Option<&str>) -> Result<(), String> {
        let (p, id) = self.group_target(id)?;
        match name {
            Some(n) => {
                if let Some(g) = self.group_mut(p, id) {
                    g.name = n.trim().to_string();
                }
                self.invalidate();
            }
            None => {
                self.layout = self.compute_layout();
                let Some(&(_, r)) = self.layout.panes.get(p).and_then(|pl| pl.labels.iter().find(|(g, _)| *g == id)) else { return Ok(()) };
                let text = self.panes[p].groups.iter().find(|g| g.id == id).map(|g| g.name.clone()).unwrap_or_default();
                let len = text.encode_utf16().count();
                crate::window::begin_edit(self, Rect::new(r.l, r.t, r.l.max(r.r).max(r.l + 120.0), r.b), &text, len, EditKind::GroupRename { pane: p, id });
            }
        }
        Ok(())
    }

    /// 標籤上的輸入框確定
    pub fn commit_group_rename(&mut self, p: usize, id: u32, text: &str) {
        if let Some(g) = self.group_mut(p, id) {
            g.name = text.trim().to_string();
        }
    }

    /// `group.color`：`#rrggbb` 或 `none`；沒有給就在標籤下開啟色票選單
    pub fn group_color(&mut self, id: Option<&str>, color: Option<&str>) -> Result<(), String> {
        let (p, id) = self.group_target(id)?;
        let Some(v) = color else {
            let items = self.group_color_items(p, id);
            self.layout = self.compute_layout();
            if let Some(&(_, r)) = self.layout.panes.get(p).and_then(|pl| pl.labels.iter().find(|(g, _)| *g == id)) {
                self.open_menu(items, r);
            }
            return Ok(());
        };
        let c = parse_color(v)?;
        if let Some(g) = self.group_mut(p, id) {
            g.color = c;
        }
        self.invalidate();
        Ok(())
    }

    fn group_color_items(&self, p: usize, id: u32) -> Vec<MenuItem> {
        let cur = self.panes[p].groups.iter().find(|g| g.id == id).and_then(|g| g.color);
        color_items(cur, &format!("group.color --id={id}"))
    }

    /// `group.toggle`：收合／展開。收合時使用中的分頁在群組裡，就切換到群組外最近的分頁（群組外沒有分頁時它照樣看得到）
    pub fn group_toggle(&mut self, id: Option<&str>) -> Result<(), String> {
        let (p, id) = self.group_target(id)?;
        let collapse = !self.panes[p].groups.iter().any(|g| g.id == id && g.collapsed);
        if let Some(g) = self.group_mut(p, id) {
            g.collapsed = collapse;
        }
        if collapse {
            let pane = &mut self.panes[p];
            if let Some(t) = tabgroup::nearest_outside(&pane.tab_groups(), id, pane.active) {
                pane.active = t;
                self.sync_tree();
            }
        }
        self.invalidate();
        Ok(())
    }

    /// `group.close`：關閉群組裡所有的分頁（記進「最近關閉的分頁」）
    pub fn group_close(&mut self, id: Option<&str>) -> Result<(), String> {
        let (p, id) = self.group_target(id)?;
        let Some(span) = tabgroup::span(&self.panes[p].tab_groups(), id) else { return Ok(()) };
        for t in span.rev() {
            if p < self.panes.len() && t < self.panes[p].tabs.len() {
                self.close_tab(p, t);
            }
        }
        Ok(())
    }

    /// `group.ungroup`：取消群組（分頁留著）
    pub fn group_ungroup(&mut self, id: Option<&str>) -> Result<(), String> {
        let (p, id) = self.group_target(id)?;
        self.panes[p].groups.retain(|g| g.id != id);
        self.regroup(p);
        self.invalidate();
        Ok(())
    }

    /// `group.newwindow`：整個群組移到新視窗
    pub fn group_new_window(&mut self, id: Option<&str>) -> Result<(), String> {
        let (p, id) = self.group_target(id)?;
        self.tab_to_new_window(p, crate::tabmove::Moving::Group(id), None);
        Ok(())
    }

    /// 拖曳群組的標籤：整組移到游標越過的分頁中線的位置（不切開別的群組）。回傳群組所在的窗格
    pub fn drag_group(&mut self, p: usize, id: u32, x: f32, y: f32) -> usize {
        self.layout = self.compute_layout();
        let to_p = self.layout.panes.iter().position(|pl| pl.strip.contains(x, y)).unwrap_or(p);
        let Some(span) = tabgroup::span(&self.panes[p].tab_groups(), id) else { return p };
        // 不含群組自己的分頁，插在第幾個
        let to = self.layout.panes[to_p]
            .tabs
            .iter()
            .enumerate()
            .filter(|&(k, r)| (to_p != p || !span.contains(&k)) && r.w() > 0.0 && (r.l + r.r) / 2.0 < x)
            .count();
        if to_p == p && to == span.start {
            return p;
        }
        let active_in = span.contains(&self.panes[p].active);
        let moved: Vec<crate::model::Tab> = self.panes[p].tabs.drain(span.clone()).collect();
        let group = if to_p != p { self.panes[p].groups.iter().position(|g| g.id == id).map(|i| self.panes[p].groups.remove(i)) } else { None };
        let mut to_p = to_p;
        if self.panes[p].tabs.is_empty() {
            self.panes.remove(p);
            if to_p > p {
                to_p -= 1;
            }
            self.active_pane = self.active_pane.min(self.panes.len() - 1);
        } else {
            let pane = &mut self.panes[p];
            if pane.active >= span.end {
                pane.active -= span.len();
            } else if pane.active >= span.start {
                pane.active = span.start.min(pane.tabs.len() - 1);
            }
        }
        let dest = &mut self.panes[to_p];
        let at = tabgroup::block_insert_at(&dest.tab_groups(), to);
        let n = moved.len();
        for (k, tab) in moved.into_iter().enumerate() {
            dest.tabs.insert(at + k, tab);
        }
        if let Some(g) = group {
            dest.groups.push(g);
        }
        if active_in || to_p != p {
            dest.active = at;
            self.active_pane = to_p;
        } else if dest.active >= at {
            dest.active += n;
        }
        if p < self.panes.len() {
            self.regroup(p);
        }
        self.sync_tree();
        self.invalidate();
        to_p
    }

    /// 群組標籤的右鍵選單：都是 `group.*` 命令（帶 `--id`）
    pub fn open_group_menu(&mut self, p: usize, id: u32, x: f32, y: f32) {
        let with_id = |a: &App, c: &str| MenuItem { action: Action::Exec(format!("{c} --id={id}")), ..a.cmd_menu_item(c) };
        let items = vec![
            with_id(self, "group.rename"),
            MenuItem { sub: self.group_color_items(p, id), ..self.cmd_menu_item("group.color") },
            with_id(self, "group.toggle"),
            MenuItem::separator(),
            with_id(self, "group.ungroup"),
            with_id(self, "group.close"),
            with_id(self, "group.newwindow"),
        ];
        self.open_menu_at(items, x, y);
    }

    /// 分頁右鍵選單中的群組項目：加入新群組、加入群組 ▸（同一個窗格的其他群組）、從群組移除
    pub fn tab_group_menu_items(&self) -> Vec<MenuItem> {
        let pane = &self.panes[self.active_pane];
        let own = pane.tab().look.group;
        let mut items = vec![self.cmd_menu_item("tab.group")];
        let others: Vec<MenuItem> = pane
            .groups
            .iter()
            .filter(|g| Some(g.id) != own)
            .map(|g| {
                let label = if g.name.is_empty() { tr!("（沒有名稱）").to_string() } else { g.name.clone() };
                MenuItem { swatch: g.color, ..MenuItem::new(label, Action::Exec(format!("tab.group --id={}", g.id))) }
            })
            .collect();
        if !others.is_empty() {
            items.push(MenuItem { sub: others, ..MenuItem::new(tr!("加入群組"), Action::None) });
        }
        if own.is_some() {
            items.push(self.cmd_menu_item("tab.ungroup"));
        }
        items
    }
}

/// `#rrggbb` 或 `none`（空字串）
fn parse_color(v: &str) -> Result<Option<Color>, String> {
    match v.trim() {
        "" | "none" => Ok(None),
        hex => Color::parse(hex).map(Some),
    }
}

/// 色票選單：八個預設色、自訂…、無；選了執行 `cmd --color=…`，目前的打勾
fn color_items(cur: Option<Color>, cmd: &str) -> Vec<MenuItem> {
    let mut items: Vec<MenuItem> = TAB_COLORS
        .iter()
        .map(|&(label, rgb)| {
            let c = Color::rgb(rgb);
            let exec = format!("{cmd} --color={}", c.to_hex());
            MenuItem { swatch: Some(c), checked: cur == Some(c), ..MenuItem::new(zing_core::i18n::tr(label), Action::Exec(exec)) }
        })
        .collect();
    items.push(MenuItem::separator());
    let custom = cur.filter(|c| !TAB_COLORS.iter().any(|&(_, rgb)| Color::rgb(rgb) == *c));
    items.push(MenuItem { swatch: custom, checked: custom.is_some(), ..MenuItem::new(tr!("自訂…"), Action::ColorPick(cmd.to_string(), cur)) });
    items.push(MenuItem { checked: cur.is_none(), ..MenuItem::new(tr!("無"), Action::Exec(format!("{cmd} --color=none"))) });
    items
}
