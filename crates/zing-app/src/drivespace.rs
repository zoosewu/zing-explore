//! 「此電腦」的磁碟機容量：列舉完成時每個磁碟機各在一條執行緒查詢（連不上的網路磁碟機可能等很久，
//! 不擋住其他磁碟機、不佔用工作池），結果經 `Msg::DriveSpace` 送回。清單的名稱欄右側畫用量長條與可用空間、
//! 大小欄是總容量；縮圖檢視在圖示下緣畫用量長條。

use std::collections::{HashMap, HashSet};

use zing_core::enumerate::DriveSpace;
use zing_core::format;
use zing_core::theme::Color;

use crate::app::App;
use crate::gfx::{Font, Rect};
use crate::services::Msg;

/// 已使用這個比例以上時長條用錯誤色（與檔案總管相同）
const NEARLY_FULL: f64 = 0.9;
/// 清單中用量長條的寬度
const BAR_W: f32 = 72.0;

#[derive(Default)]
pub struct DriveSpaces {
    /// 鍵是小寫的根目錄（`c:\`）
    known: HashMap<String, DriveSpace>,
    inflight: HashSet<String>,
}

impl DriveSpaces {
    pub fn get(&self, root: &str) -> Option<DriveSpace> {
        self.known.get(&root.to_lowercase()).copied()
    }

    pub fn store(&mut self, root: &str, space: Option<DriveSpace>) {
        let key = root.to_lowercase();
        self.inflight.remove(&key);
        match space {
            Some(s) => self.known.insert(key, s),
            None => self.known.remove(&key),
        };
    }
}

/// 用量長條的顏色：快滿時是錯誤色
pub fn bar_color(space: DriveSpace, normal: Color, error: Color) -> Color {
    if space.used() >= NEARLY_FULL { error } else { normal }
}

impl App {
    /// 重新查詢分頁 `(p, t)`（「此電腦」）列出的每個磁碟機；查詢中的不重複
    pub fn query_drive_space(&mut self, p: usize, t: usize) {
        let tab = &self.panes[p].tabs[t];
        let roots: Vec<String> = tab.view.iter().map(|&e| tab.listing.name_string(e as usize)).collect();
        for root in roots {
            let key = root.to_lowercase();
            if !self.drive_space.inflight.insert(key.clone()) {
                continue;
            }
            let n = self.notifier.clone();
            let spawned = std::thread::Builder::new().name("zing-drive-space".into()).spawn(move || {
                let space = zing_core::enumerate::drive_space(&root);
                n.send(Msg::DriveSpace { root, space });
            });
            if spawned.is_err() {
                self.drive_space.inflight.remove(&key);
            }
        }
    }

    /// 清單的一列：名稱欄右側（名稱之後 `name_end` 到 `r`）畫用量長條與「X 可用」，放不下時只畫文字或都不畫
    pub fn paint_drive_space(&self, root: &str, name_end: f32, r: f32, t: f32, b: f32, text: Color) {
        let Some(space) = self.drive_space.get(root) else { return };
        let g = &self.gfx;
        let label = zing_core::tr!("{free} 可用", free = format::size_short(space.free));
        // 文字的位置固定（以最寬的數字量），各列的長條才會對齊
        let slot = g.measure(zing_core::tr!("{free} 可用", free = "888.8 GB").as_str(), Font::Text);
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
        self.drive_space.get(root).map(|s| format::size_short(s.total))
    }
}
