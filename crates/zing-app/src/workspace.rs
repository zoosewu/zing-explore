//! 工作區：把目前視窗的窗格與分頁（含群組、釘選、樹狀列與欄寬）存成一個名稱，之後在新視窗開啟。
//! 存在 session.toml 的 `workspaces`，所有視窗共用（`Shared::Workspaces`，新視窗經 `Inherit` 接手）。
//! 選單（「⋯ → 分頁與窗格 → 工作區」）由 `workspace_menu_items` 展開：每個工作區、儲存、刪除 ▸。

use crate::app::App;
use crate::menu::{Action, MenuItem};
use crate::settings::Workspace;
use zing_core::tr;

impl App {
    /// `workspace.save`：目前的視窗存成 `name`（同名的取代）
    pub fn workspace_save(&mut self, name: Option<&str>) -> Result<(), String> {
        // 命令語言沒有跳脫：名稱裡的 `"` 換成全形，選單的命令才找得到它
        let name = name.map(str::trim).filter(|n| !n.is_empty()).ok_or(tr!("請輸入工作區的名稱"))?.replace('"', "＂");
        let name = name.as_str();
        let mut window = self.session_snapshot().window_part();
        window.window = None;
        let list = &mut self.session.workspaces;
        match list.iter_mut().find(|w| w.name.eq_ignore_ascii_case(name)) {
            Some(w) => w.window = window,
            None => list.push(Workspace { name: name.to_string(), window }),
        }
        self.workspaces_changed();
        self.set_status(tr!("已儲存工作區「{name}」", name = name.to_string()), false);
        Ok(())
    }

    /// `workspace.open`：在新視窗開啟（位置比這個視窗往右下錯開）；沒有指定名稱時列出工作區
    pub fn workspace_open(&mut self, name: Option<&str>) -> Result<(), String> {
        let Some(name) = name else {
            let (w, _) = self.gfx.size();
            let items = self.workspace_menu_item().sub;
            self.open_menu_at(items, w / 2.0 - 120.0, self.layout.toolbar.b + 8.0);
            return Ok(());
        };
        let w = self.find_workspace(name)?.window.clone();
        let rect = crate::window::placement(self.hwnd).map(|p| {
            let step = (32.0 * self.gfx.scale()) as i32;
            (p.x + step, p.y + step, p.w, p.h)
        });
        let (isolated, inherit) = (self.isolated, Some(self.inherit_for_new_window()));
        crate::hub::open_window(crate::hub::WindowInit { restore: Some(w), rect, isolated, inherit, ..Default::default() });
        Ok(())
    }

    /// `workspace.delete`
    pub fn workspace_delete(&mut self, name: Option<&str>) -> Result<(), String> {
        let name = self.find_workspace(name.ok_or(tr!("請指定工作區的名稱"))?)?.name.clone();
        self.session.workspaces.retain(|w| w.name != name);
        self.workspaces_changed();
        self.set_status(tr!("已刪除工作區「{name}」", name = name), false);
        Ok(())
    }

    fn find_workspace(&self, name: &str) -> Result<&Workspace, String> {
        self.session.workspaces.iter().find(|w| w.name.eq_ignore_ascii_case(name.trim())).ok_or_else(|| tr!("找不到工作區「{name}」", name = name.to_string()))
    }

    fn workspaces_changed(&mut self) {
        self.save_session();
        self.broadcast(crate::hub::Shared::Workspaces(self.session.workspaces.clone()));
    }

    pub fn on_shared_workspaces(&mut self, list: Vec<Workspace>) {
        self.session.workspaces = list;
    }

    /// 選單中的「工作區」：每個工作區（點了在新視窗開啟）、儲存目前的視窗…、刪除 ▸
    pub fn workspace_menu_item(&self) -> MenuItem {
        let open = |w: &Workspace| MenuItem::new(w.name.clone(), Action::Exec(format!("workspace.open --name={}", quoted(&w.name))));
        let mut sub: Vec<MenuItem> = self.session.workspaces.iter().map(open).collect();
        if !sub.is_empty() {
            sub.push(MenuItem::separator());
        }
        let ask = format!("workspace.save --name=\"{{ask:{}}}\"", tr!("工作區的名稱"));
        sub.push(MenuItem { cmd: Some("workspace.save".into()), ..MenuItem::new(tr!("儲存目前的視窗…"), Action::Exec(ask)) });
        let delete: Vec<MenuItem> = self
            .session
            .workspaces
            .iter()
            .map(|w| MenuItem::new(w.name.clone(), Action::Exec(format!("workspace.delete --name={}", quoted(&w.name)))))
            .collect();
        sub.push(MenuItem { enabled: !delete.is_empty(), sub: delete, ..MenuItem::new(tr!("刪除工作區"), Action::None) });
        MenuItem { sub, ..MenuItem::new(tr!("工作區"), Action::None) }
    }
}

/// 命令參數的引號（名稱裡的 `"` 換成全形，命令語言沒有跳脫）
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "＂"))
}
