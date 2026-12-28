//! 「此電腦」的磁碟機：容量與磁碟區標籤（`zing_core::drive`）。每個磁碟機各在一條執行緒查詢（連不上的網路磁碟機
//! 可能等很久，不擋住其他磁碟機、不佔用工作池），結果經 `Msg::DriveInfo` 送回。清單、縮圖、樹狀列顯示「標籤 (C:)」；
//! 用量長條與「可用 / 總容量」在清單的名稱欄右側、縮圖檢視的圖示下緣與名稱下方；清單的大小欄是總容量。
//! 重新命名磁碟機是改標籤（`EditKind::DriveLabel`）：沒有權限時以 UAC 執行 zing 自己（`drive::set_label_arg`，main.rs）。

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use zing_core::drive::{self, DriveInfo, DriveSpace};
use zing_core::theme::Color;
use zing_core::{format, tr};

use crate::app::App;
use crate::gfx::{Font, Rect};
use crate::services::Msg;

/// 已使用這個比例以上時長條用錯誤色（與檔案總管相同）
const NEARLY_FULL: f64 = 0.9;
/// 清單中用量長條的寬度
const BAR_W: f32 = 72.0;

/// 冒煙測試：改標籤時不真的改，記下（根目錄, 標籤）
pub static TEST_SET_LABEL: Mutex<Option<Vec<(String, String)>>> = Mutex::new(None);

#[derive(Default)]
pub struct Drives {
    /// 鍵是小寫的根目錄（`c:\`）
    known: HashMap<String, DriveInfo>,
    inflight: HashSet<String>,
}

impl Drives {
    pub fn get(&self, root: &str) -> Option<&DriveInfo> {
        self.known.get(&root.to_lowercase())
    }

    pub fn space(&self, root: &str) -> Option<DriveSpace> {
        self.get(root)?.space
    }

    /// 顯示的名稱（「標籤 (C:)」）；還沒查到時是 None
    pub fn title(&self, root: &str) -> Option<String> {
        self.get(root).map(|i| i.title(root))
    }

    pub fn store(&mut self, root: &str, info: DriveInfo) {
        let key = root.to_lowercase();
        self.inflight.remove(&key);
        self.known.insert(key, info);
    }
}

/// 用量長條的顏色：快滿時是錯誤色
pub fn bar_color(space: DriveSpace, normal: Color, error: Color) -> Color {
    if space.used() >= NEARLY_FULL { error } else { normal }
}

/// 長條旁的容量：「51.4 GB 可用 / 194.2 GB」
pub fn space_text(space: DriveSpace) -> String {
    tr!("{free} 可用 / {total}", free = format::size_short(space.free), total = format::size_short(space.total))
}

impl App {
    /// 容量的文字最寬是多少（以最寬的數字量）
    pub fn drive_space_width(&self) -> f32 {
        self.gfx.measure(tr!("{free} 可用 / {total}", free = "888.8 GB", total = "888.8 GB").as_str(), Font::Text)
    }

    /// 查詢磁碟機的資訊；查詢中的不重複
    pub fn query_drives(&mut self, roots: Vec<String>) {
        for root in roots {
            let key = root.to_lowercase();
            if !self.drives.inflight.insert(key.clone()) {
                continue;
            }
            let n = self.notifier.clone();
            let spawned = std::thread::Builder::new().name("zing-drive-info".into()).spawn(move || {
                let info = DriveInfo::query(&root);
                n.send(Msg::DriveInfo { root, info });
            });
            if spawned.is_err() {
                self.drives.inflight.remove(&key);
            }
        }
    }

    /// 分頁 `(p, t)`（「此電腦」）列出的每個磁碟機
    pub fn query_listed_drives(&mut self, p: usize, t: usize) {
        let tab = &self.panes[p].tabs[t];
        let roots = tab.view.iter().map(|&e| tab.listing.name_string(e as usize)).collect();
        self.query_drives(roots);
    }

    /// 樹狀列的磁碟機（名稱顯示標籤）
    pub fn query_tree_drives(&mut self) {
        let roots = self.tree.nodes.iter().filter(|n| n.kind == crate::model::NodeKind::Drive).map(|n| n.path.clone()).collect();
        self.query_drives(roots);
    }

    /// 磁碟機 `root` 目前的標籤（重新命名的初始文字）；不能改時是原因
    pub fn drive_label_for_edit(&self, root: &str) -> Result<String, &'static str> {
        let Some(info) = self.drives.get(root) else { return Err(tr!("正在讀取磁碟機的資訊")) };
        if !info.kind.label_editable() {
            return Err(tr!("這個磁碟機不能變更標籤"));
        }
        info.label.clone().ok_or(tr!("磁碟機沒有媒體或無法存取"))
    }

    /// 改磁碟機 `root` 的標籤（重新命名的結果）：在背景改，需要時跳出 UAC，完成後重新查詢
    pub fn set_drive_label(&mut self, root: String, label: String) {
        if self.drives.get(&root).and_then(|i| i.label.as_deref()) == Some(label.as_str()) {
            return;
        }
        let n = self.notifier.clone();
        let spawned = std::thread::Builder::new().name("zing-drive-label".into()).spawn(move || {
            let test = TEST_SET_LABEL.lock().unwrap().as_mut().map(|t| t.push((root.clone(), label.clone()))).is_some();
            let result = if test { Ok(()) } else { apply_label(&root, &label) };
            match &result {
                Ok(()) => n.status(tr!("已變更磁碟機標籤"), false),
                Err(None) => n.status(tr!("已取消"), false),
                Err(Some(e)) => n.status(tr!("無法變更磁碟機標籤：{e}", e), true),
            }
            let mut info = DriveInfo::query(&root);
            if test && result.is_ok() {
                info.label = Some(label);
            }
            n.send(Msg::DriveInfo { root, info });
        });
        if spawned.is_err() {
            self.set_status(tr!("無法變更磁碟機標籤"), true);
        }
    }

    /// 清單的一列：名稱欄右側（名稱之後 `name_end` 到 `r`）畫用量長條與容量。
    /// 放不下時先縮短成「X 可用」（總容量在大小欄），再拿掉長條，最後都不畫
    pub fn paint_drive_space(&self, root: &str, name_end: f32, r: f32, t: f32, b: f32, text: Color) {
        let Some(space) = self.drives.space(root) else { return };
        let g = &self.gfx;
        // 文字的位置固定（以最寬的數字量），各列的長條才會對齊
        let (mut label, mut slot) = (space_text(space), self.drive_space_width());
        if r - slot.max(g.measure(&label, Font::Text)) - 10.0 - BAR_W < name_end + 16.0 {
            label = tr!("{free} 可用", free = format::size_short(space.free));
            slot = g.measure(tr!("{free} 可用", free = "888.8 GB").as_str(), Font::Text);
        }
        let text_l = r - slot.max(g.measure(&label, Font::Text));
        if text_l < name_end + 16.0 {
            return;
        }
        g.text(&label, Font::TextRight, Rect::new(text_l, t, r, b), text);
        let bar_l = text_l - 10.0 - BAR_W;
        if bar_l >= name_end + 16.0 {
            let mid = (t + b) / 2.0;
            let fill = bar_color(space, text.with_alpha(170), self.theme.color.error);
            crate::view::paint_meter(g, Rect::new(bar_l, mid - 3.0, text_l - 10.0, mid + 3.0), space.used(), fill, text.with_alpha(40));
        }
    }

    /// 大小欄：磁碟機的總容量
    pub fn drive_total_text(&self, root: &str) -> Option<String> {
        self.drives.space(root).map(|s| format::size_short(s.total))
    }
}

/// 改標籤；沒有權限時以 UAC 執行 zing 自己（main.rs 的 `--set-volume-label=`）。使用者取消 UAC 時是 Err(None)
fn apply_label(root: &str, label: &str) -> Result<(), Option<String>> {
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
    match drive::set_label(root, label) {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
            let exe = std::env::current_exe().map_err(|e| Some(e.to_string()))?;
            match crate::index::run_elevated(&exe.to_string_lossy(), &drive::set_label_arg(root, label)) {
                Ok(0) => Ok(()),
                Ok(code) => Err(Some(windows::core::Error::from_hresult(windows::core::HRESULT::from_win32(code)).message())),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(Some(e.message())),
    }
}

/// 以系統管理員身分執行時（`--set-volume-label=`）：改標籤後結束，結束代碼是 Win32 錯誤碼（0 是成功）
pub fn elevated_main(args: &[String]) -> Option<i32> {
    let (root, label) = args.iter().find_map(|a| drive::parse_set_label_arg(a))?;
    Some(match drive::set_label(&root, &label) {
        Ok(()) => 0,
        // HRESULT_FROM_WIN32 的低 16 位是 Win32 錯誤碼
        Err(e) if (e.code().0 as u32) >> 16 == 0x8007 => (e.code().0 as u32 & 0xFFFF) as i32,
        Err(_) => 1,
    })
}
